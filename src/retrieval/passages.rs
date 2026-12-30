//! How a page is split into the passages that get a vector each: windows of
//! tokens that overlap, within the sections that its headings make.
//!
//! A saved list of passages belongs to the text it was made from, so one made by an
//! older version of this file still fits; it is only cut in another way. A passage
//! that stays the same when pages are split anew keeps its vector.
use sha2::{Digest, Sha256};
use std::ops::Range;
use tokenizers::Tokenizer;

/// Increase this to have all pages split anew, by the next `trk prepare`.
const VERSION: u32 = 1;
/// Tokens in a passage, and from the start of one to the start of the next.
const WINDOW: usize = 336;
const STEP: usize = 288;
/// Characters of the page title and of the headings that go with each passage.
const NAME_CHARS: usize = 180;
/// Text is split into tokens in parts of about this many bytes, because the
/// tokenizer needs a hundred times the memory of the text.
const PART: usize = 64 * 1024;

/// Identifies a text by its SHA-256 digest, cut to 128 bits.
pub type Key = [u8; 16];

pub fn key(hash: Sha256) -> Key {
    let digest: [u8; 32] = hash.finalize().into();
    *digest.first_chunk().unwrap()
}

/// A part of a page that starts at a heading or at the top.
pub struct Section<'a> {
    /// The page title, and the heading with those it is under.
    pub names: String,
    /// Where it starts in the page.
    pub start: usize,
    pub text: &'a str,
    /// Changes with anything that decides which passages it has.
    pub key: Key,
}

/// The heading in a line and its level. Text in fenced code counts too.
fn heading(line: &str) -> Option<(usize, &str)> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    let is_heading = (1..=6).contains(&level) && rest.starts_with(char::is_whitespace);
    // Something has to follow the space, if only another one.
    (is_heading && rest.chars().nth(1).is_some()).then(|| (level, rest.trim()))
}

fn clip(text: &str) -> &str {
    let end = text.char_indices().nth(NAME_CHARS);
    &text[..end.map_or(text.len(), |(i, _)| i)]
}

pub fn sections<'a>(path: &str, text: &'a str) -> Vec<Section<'a>> {
    let title = text.lines().find(|line| line.starts_with("# "));
    let title = title.map_or(path, |line| line.trim_start_matches(['#', ' ']).trim());
    let version = Sha256::new().chain_update(VERSION.to_le_bytes());
    let mut sections = vec![];
    let mut headings: Vec<&str> = vec![];
    let mut add = |headings: &[&str], range: Range<usize>| {
        if range.is_empty() {
            return;
        }
        let names = format!("{}\n{}", clip(title), clip(&headings.join(" > ")));
        let text = &text[range.clone()];
        let hash = version
            .clone()
            .chain_update((names.len() as u64).to_le_bytes());
        sections.push(Section {
            key: key(hash.chain_update(&names).chain_update(text)),
            names,
            start: range.start,
            text,
        });
    };
    let (mut start, mut offset) = (0, 0);
    for line in text.split_inclusive('\n') {
        if let Some((level, heading)) = heading(line.strip_suffix('\n').unwrap_or(line)) {
            add(&headings, start..offset);
            headings.truncate(level - 1);
            headings.push(heading);
            start = offset;
        }
        offset += line.len();
    }
    add(&headings, start..offset);
    sections
}

/// The passages of a section, as places in its text.
pub fn split(tokenizer: &Tokenizer, text: &str) -> Result<Vec<Range<usize>>, String> {
    let mut tokens = vec![];
    let mut start = 0;
    while start < text.len() {
        let mut end = text.floor_char_boundary(start + PART);
        if end < text.len() {
            // Not inside a word, unless it is longer than all of this.
            let space = text[start..end].rfind(char::is_whitespace);
            end = space
                .filter(|space| *space > 0)
                .map_or(end, |space| start + space);
        }
        let part = tokenizer
            .encode(&text[start..end], false)
            .map_err(|e| e.to_string())?;
        let places = part.get_offsets().iter();
        tokens.extend(places.map(|(from, to)| start + from..start + to));
        start = end;
    }
    let mut passages = vec![];
    for first in (0..tokens.len()).step_by(STEP) {
        let end = tokens.len().min(first + WINDOW);
        let passage = tokens[first].start..tokens[end - 1].end;
        if text
            .get(passage.clone())
            .is_some_and(|p| !p.trim().is_empty())
        {
            passages.push(passage);
        }
        if end == tokens.len() {
            break;
        }
    }
    Ok(passages)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits at spaces and punctuation, and knows no word.
    fn tokenizer() -> Tokenizer {
        let json = r#"{"version":"1.0","added_tokens":[],"normalizer":null,
            "pre_tokenizer":{"type":"BertPreTokenizer"},"post_processor":null,"decoder":null,
            "model":{"type":"WordLevel","vocab":{"[UNK]":0},"unk_token":"[UNK]"}}"#;
        Tokenizer::from_bytes(json).unwrap()
    }

    fn found(path: &str, text: &str) -> Vec<(String, usize, String)> {
        let sections = sections(path, text).into_iter();
        sections
            .map(|s| (s.names, s.start, s.text.into()))
            .collect()
    }

    #[test]
    fn sections_start_at_headings_and_know_what_they_are_under() {
        let text = "intro\n# Pump\n## A ##\nx\n#### Deep\n## B\n#tag\n####### seven\n#  \nend";
        let name = |s: &str| format!("Pump\n{s}");
        assert_eq!(
            found("p.md", text),
            [
                (name(""), 0, "intro\n".into()),
                (name("Pump"), 6, "# Pump\n".into()),
                (name("Pump > A ##"), 13, "## A ##\nx\n".into()),
                (name("Pump > A ## > Deep"), 23, "#### Deep\n".into()),
                (name("Pump > B"), 33, "## B\n#tag\n####### seven\n".into()),
                (name(""), 57, "#  \nend".into()),
            ]
        );
        assert_eq!(found("p.md", "no title")[0].0, "p.md\n");
        assert!(found("p.md", "").is_empty());
        let long = format!("# {}", "é".repeat(500));
        assert_eq!(found("p.md", &long)[0].0.chars().count(), 2 * 180 + 1);
    }

    #[test]
    fn passages_overlap_and_cover_the_text() {
        let words = |n: usize| (0..n).map(|i| format!("é{i} ")).collect::<String>();
        let ranges = |text: &str| -> Vec<(usize, usize)> {
            let passages = split(&tokenizer(), text).unwrap().into_iter();
            // From which word to which.
            let count = |s: &str| s.split_whitespace().count();
            passages
                .map(|p| (count(&text[..p.start]), count(&text[..p.end])))
                .collect()
        };
        assert_eq!(ranges(""), []);
        assert_eq!(ranges(" \n "), []);
        assert_eq!(ranges(&words(1)), [(0, 1)]);
        assert_eq!(ranges(&words(336)), [(0, 336)]);
        assert_eq!(ranges(&words(337)), [(0, 336), (288, 337)]);
        assert_eq!(ranges(&words(700)), [(0, 336), (288, 624), (576, 700)]);
        // Longer than what goes to the tokenizer at once.
        let long = words(20_000);
        assert!(long.len() > 2 * PART);
        let expected: Vec<_> = (0..)
            .map(|i| (i * STEP, (i * STEP + WINDOW).min(20_000)))
            .take(ranges(&long).len())
            .collect();
        assert_eq!(ranges(&long), expected);
        assert_eq!(expected.last().unwrap().1, 20_000);
        // One word without an end.
        assert_eq!(ranges(&"é".repeat(PART)).len(), 1);
    }
}
