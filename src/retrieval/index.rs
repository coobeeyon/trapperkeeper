//! Where each word of a page is, so that a search need not go through its text.
use super::{each_term, lower, STOP_WORDS};
use std::collections::HashMap;

/// The search terms of one page's text, without stop words, and the places they
/// are in. A place is the byte offset of the run of non-whitespace characters
/// that the term is part of: excerpts always hold such runs as a whole, so a
/// term is in an excerpt if its place is.
///
/// Kept as the bytes that `cache` saves, integers in little-endian order:
/// the number of terms; for each term in ascending order the ends of its name
/// and of its places, each counted from the start of the block it is in; the
/// block of names; and the block of places, as differences in LEB128.
pub struct Index(Vec<u8>);

const TABLE_ROW: usize = 8;

impl Index {
    pub fn new(text: &str) -> Self {
        let mut places: HashMap<String, Vec<u32>> = HashMap::new();
        for run in text.split_whitespace() {
            let at = (run.as_ptr() as usize - text.as_ptr() as usize) as u32;
            each_term(&lower(run), |term| match places.get_mut(term) {
                Some(places) if places.last() == Some(&at) => (),
                Some(places) => places.push(at),
                None => {
                    places.insert(term.to_string(), vec![at]);
                }
            });
        }
        let mut places: Vec<_> = places
            .into_iter()
            .filter(|(term, _)| !STOP_WORDS.contains(&term.as_str()))
            .collect();
        places.sort_unstable();
        let (mut table, mut names, mut deltas) = (vec![], vec![], vec![]);
        for (term, places) in &places {
            names.extend(term.as_bytes());
            let mut previous = 0;
            for place in places {
                let mut delta = place - previous;
                previous = *place;
                while delta >= 0x80 {
                    deltas.push(delta as u8 | 0x80);
                    delta >>= 7;
                }
                deltas.push(delta as u8);
            }
            table.extend((names.len() as u32).to_le_bytes());
            table.extend((deltas.len() as u32).to_le_bytes());
        }
        let count = (places.len() as u32).to_le_bytes();
        Self([&count[..], &table, &names, &deltas].concat())
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The places of a term in ascending order.
    pub fn places(&self, term: &str) -> Vec<u32> {
        self.find(term).unwrap_or_default()
    }

    /// None if the term is not there. Damaged bytes cannot cause a panic.
    fn find(&self, term: &str) -> Option<Vec<u32>> {
        let number = |at: usize| {
            let bytes = self.0.get(at..at + 4)?;
            Some(u32::from_le_bytes(bytes.try_into().ok()?) as usize)
        };
        let count = number(0)?;
        // Where the names and the places of the first `row` terms end.
        let ends = |row: usize| match row {
            0 => Some((0, 0)),
            _ => {
                let at = 4 + (row - 1) * TABLE_ROW;
                Some((number(at)?, number(at + 4)?))
            }
        };
        let names = 4 + count * TABLE_ROW;
        let deltas = names + ends(count)?.0;
        let (mut low, mut high) = (0, count);
        while low < high {
            let row = (low + high) / 2;
            let (start, end) = (ends(row)?, ends(row + 1)?);
            let name = self.0.get(names + start.0..names + end.0)?;
            match name.cmp(term.as_bytes()) {
                std::cmp::Ordering::Less => low = row + 1,
                std::cmp::Ordering::Greater => high = row,
                std::cmp::Ordering::Equal => {
                    return Some(decode(self.0.get(deltas + start.1..deltas + end.1)?));
                }
            }
        }
        None
    }
}

fn decode(deltas: &[u8]) -> Vec<u32> {
    let mut places = vec![];
    let (mut place, mut delta, mut shift) = (0u32, 0u32, 0);
    for byte in deltas {
        delta |= u32::from(byte & 0x7f).wrapping_shl(shift);
        shift += 7;
        if byte & 0x80 == 0 {
            place = place.wrapping_add(delta);
            places.push(place);
            (delta, shift) = (0, 0);
        }
    }
    places
}

#[cfg(test)]
mod tests {
    use super::super::{corpus::digest, terms};
    use super::*;

    const TEXT: &str = "# Pump room\r\n\n\
        The *pump's* valves, valve-key/v1.2 and src/pump.rs: don't touch the pump.\n\
        ΌΣΟΣ ΣΑΣ. İstanbul's\u{3000}旧資料 Ärger\u{a0}ﬁne --- ... 's 2026-01-31 **Label**text\n";

    #[test]
    fn an_index_has_every_term_in_every_run_of_text_that_has_it() {
        let index = Index::new(TEXT);
        let mut expected = std::collections::BTreeMap::<String, Vec<u32>>::new();
        for run in TEXT.split_whitespace() {
            let at = run.as_ptr() as u32 - TEXT.as_ptr() as u32;
            for term in terms(run) {
                expected.entry(term).or_default().push(at);
            }
        }
        // Splitting at whitespace first makes no difference to the terms.
        assert!(expected.keys().eq(&terms(TEXT)));
        for (term, places) in &expected {
            assert_eq!(index.places(term), *places, "{term}");
        }
        for absent in ["", "a", "the", "pum", "pumpe", "zzz", "'"] {
            assert_eq!(index.places(absent), [0; 0], "{absent}");
        }
        assert_eq!(Index::new("").places("pump"), [0; 0]);
        let far = format!("pump {} pump", "x ".repeat(100_000));
        assert_eq!(Index::new(&far).places("pump"), [0, 200_006]);
    }

    #[test]
    fn damaged_bytes_do_not_panic() {
        let bytes = Index::new(TEXT).0;
        for i in 0..bytes.len() {
            Index::from_bytes(bytes[..i].to_vec()).places("pump");
            for value in [0, 0x7f, 0xff] {
                let mut bytes = bytes.clone();
                bytes[i] = value;
                Index::from_bytes(bytes).places("pump");
            }
        }
    }

    /// Saved indexes are used again by later versions of trk. Any edit to this file
    /// or `words.rs` makes them build new ones, see `cache::CODE`. If this fails
    /// without such an edit, something else changes what an index holds, and
    /// `cache::format` has to cover it. Then put the new digest here.
    #[test]
    fn a_changed_index_needs_a_new_cache_format() {
        assert_eq!(
            (
                super::super::cache::FORMAT,
                &digest(Index::new(TEXT).as_bytes())[..16]
            ),
            (1, "bc99c22918a192fa")
        );
    }
}
