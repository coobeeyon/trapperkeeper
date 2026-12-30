//! Saved vectors of a wiki's passages. Making them all takes minutes, so they are
//! kept apart from the other saved data, which is cheap to make again.
//!
//! Nothing is found by page or file name. A vector belongs to the digest of the
//! text that the model read, and the list of a section's passages to the digest
//! of that section and of the code that splits it. A text that changed is thus
//! simply not there yet, and no search can use an old vector for a new text.
//! The file holds digests, places and vectors, but no text.
use super::{
    corpus::Page,
    model::{self, Files, Known, Model},
    passages::{self, key, Key, Section},
    profile::{Kind, Profile},
    store::{is_locked, Blocked, Store, FILE_LIMIT},
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Instant;

const FILE: &str = "vectors";
const LOCK: &str = "vectors.lock";
/// Changes with the layout of the file.
const FORMAT: &str = "trk vectors 1\n";
const NUMBER: usize = 4;
/// To guess how many passages a text will have.
const BYTES_PER_PASSAGE: usize = 1000;

/// A passage: its place in its section, and what its vector is found by.
#[derive(Clone)]
pub struct Passage {
    place: Range<usize>,
    key: Key,
}

#[derive(Default)]
pub struct Vectors {
    pub known: Known,
    identity: model::Digest32,
    /// Numbers in a vector, or 0 as long as there is none.
    size: usize,
    sections: HashMap<Key, Vec<Passage>>,
    rows: HashMap<Key, usize>,
    numbers: Vec<f32>,
}

/// Reads parts of a file. None if it ends too early.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn number(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.array()?) as usize)
    }
}

impl Vectors {
    /// What is saved. Empty if there is nothing to be used.
    pub fn read(git_dir: &Path) -> Self {
        Store::open(git_dir, false)
            .and_then(|store| store.read(FILE, FORMAT))
            .and_then(|bytes| Self::from_bytes(&bytes))
            .unwrap_or_default()
    }

    /// Forgets vectors that another model made.
    pub fn only_from(self, files: &Files) -> Self {
        let mut vectors = self;
        if vectors.identity != files.identity {
            vectors = Self {
                identity: files.identity,
                ..Self::default()
            };
        }
        vectors.known = files.known;
        vectors
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let mut bytes = Bytes(bytes);
        let mut vectors = Self::default();
        for value in &mut vectors.known.stat {
            *value = u64::from_le_bytes(bytes.array()?);
        }
        vectors.known.digest = bytes.array()?;
        vectors.identity = bytes.array()?;
        vectors.size = bytes.number()?;
        for _ in 0..bytes.number()? {
            let (key, count) = (bytes.array()?, bytes.number()?);
            let mut passages = vec![];
            for _ in 0..count {
                passages.push(Passage {
                    place: bytes.number()?..bytes.number()?,
                    key: bytes.array()?,
                });
            }
            vectors.sections.insert(key, passages);
        }
        for row in 0..bytes.number()? {
            vectors.rows.insert(bytes.array()?, row);
        }
        let (numbers, _) = bytes.0.as_chunks::<NUMBER>();
        vectors.numbers = numbers.iter().map(|x| f32::from_le_bytes(*x)).collect();
        (vectors.numbers.len() == vectors.rows.len() * vectors.size).then_some(vectors)
    }

    fn to_bytes(&self) -> Option<Vec<u8>> {
        let number = |n: usize| Some(u32::try_from(n).ok()?.to_le_bytes());
        let mut bytes = Vec::with_capacity(self.numbers.len() * NUMBER * 9 / 8);
        for value in self.known.stat {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(self.known.digest);
        bytes.extend(self.identity);
        bytes.extend(number(self.size)?);
        bytes.extend(number(self.sections.len())?);
        for (key, passages) in &self.sections {
            bytes.extend(key);
            bytes.extend(number(passages.len())?);
            for passage in passages {
                bytes.extend(number(passage.place.start)?);
                bytes.extend(number(passage.place.end)?);
                bytes.extend(passage.key);
            }
        }
        let mut keys: Vec<_> = self.rows.iter().collect();
        keys.sort_unstable_by_key(|(_, row)| **row);
        bytes.extend(number(keys.len())?);
        keys.iter().for_each(|(key, _)| bytes.extend(*key));
        bytes.extend(self.numbers.iter().flat_map(|x| x.to_le_bytes()));
        Some(bytes)
    }

    /// Whether the file has room for this many more vectors.
    pub fn has_room_for(&self, more: usize) -> bool {
        let each = self.size * NUMBER + 2 * size_of::<Key>() + 2 * NUMBER;
        (self.rows.len() + more).saturating_mul(each) < FILE_LIMIT
    }

    fn get(&self, key: &Key) -> Option<&[f32]> {
        let start = self.rows.get(key)? * self.size;
        self.numbers.get(start..start + self.size)
    }

    fn insert(&mut self, key: Key, vector: Vec<f32>) -> Result<(), String> {
        if self.rows.is_empty() {
            self.size = vector.len();
        }
        if self.size != vector.len() {
            return Err("the model gives vectors of different sizes".into());
        }
        self.rows.insert(key, self.rows.len());
        self.numbers.extend(vector);
        Ok(())
    }

    /// Drops what these sections do not need if it is more than `spare` percent
    /// of the rest.
    fn prune(&mut self, sections: &[Located], spare: usize) {
        let sections: HashSet<_> = sections.iter().map(|s| s.section.key).collect();
        let passages = |key| self.sections.get(key).into_iter().flatten();
        let used: HashSet<Key> = sections.iter().flat_map(passages).map(|p| p.key).collect();
        let used_rows = self.rows.keys().filter(|key| used.contains(*key)).count();
        if (self.rows.len() - used_rows) * 100 <= used_rows * spare {
            return;
        }
        self.sections.retain(|key, _| sections.contains(key));
        let old = std::mem::take(&mut self.rows);
        let numbers = std::mem::take(&mut self.numbers);
        for (key, row) in old.into_iter().filter(|(key, _)| used.contains(key)) {
            self.rows.insert(key, self.rows.len());
            let start = row * self.size;
            self.numbers.extend(&numbers[start..start + self.size]);
        }
    }
}

/// A section and the position of its page.
pub struct Located<'a> {
    page: usize,
    section: Section<'a>,
}

/// The sections of all pages that get vectors. A diary does not: it mentions a
/// little of everything, so some part of it is near to any search, and it can be
/// longer than all other pages together and change all the time.
pub fn locate(pages: &[Page]) -> Vec<Located<'_>> {
    let pages = pages.iter().enumerate();
    let pages = pages.filter(|(_, p)| Profile::new(&p.path, &p.text, p.raw).kind != Kind::Diary);
    let located = pages.flat_map(|(page, p)| {
        let sections = passages::sections(&p.path, &p.text).into_iter();
        sections.map(move |section| Located { page, section })
    });
    located.collect()
}

/// How many passages the pages have, and how many of those have no vector yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count {
    pub all: usize,
    pub missing: usize,
}

/// The passage of a page that is nearest to a search.
pub struct Near {
    /// Cosine of the angle between the two vectors, at most 1.
    pub similarity: f32,
    /// Where its section is in the page.
    pub section: Range<usize>,
    /// Where it is in the page.
    pub place: Range<usize>,
}

/// How much work `fill` may do.
pub struct Limits {
    pub threads: usize,
    pub passages: usize,
    pub until: Option<Instant>,
}

impl Vectors {
    /// Counts passages. Those of a section that is not split yet are a guess.
    pub fn count(&self, sections: &[Located]) -> Count {
        let mut count = Count { all: 0, missing: 0 };
        for Located { section, .. } in sections {
            let (all, missing) = match self.sections.get(&section.key) {
                Some(passages) => {
                    let missing = passages.iter().filter(|p| !self.rows.contains_key(&p.key));
                    (passages.len(), missing.count())
                }
                None => {
                    let guess = 1 + section.text.len() / BYTES_PER_PASSAGE;
                    (guess, guess)
                }
            };
            count.all += all;
            count.missing += missing;
        }
        count
    }

    /// Splits the sections that are new and makes vectors that are missing. Calls
    /// `each` with the number made and the number to make, after every one.
    pub fn fill(
        &mut self,
        sections: &[Located],
        model: &Model,
        limits: &Limits,
        mut each: impl FnMut(&Self, usize, usize) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut new = HashSet::new();
        let new: Vec<_> = sections
            .iter()
            .map(|s| &s.section)
            .filter(|s| !self.sections.contains_key(&s.key) && new.insert(s.key))
            .collect();
        let split = |_: &(), section: &&Section| {
            let places = passages::split(&model.tokenizer, section.text)?.into_iter();
            let passages = places.map(|place| {
                let input = model::input(&section.names, &section.text[place.clone()]);
                let key = key(Sha256::new().chain_update(input));
                Passage { place, key }
            });
            Ok((section.key, passages.collect()))
        };
        side_by_side(
            &new,
            limits.threads,
            None,
            || (),
            split,
            |(key, passages)| {
                self.sections.insert(key, passages);
                Ok(())
            },
        )?;

        let mut missing_in_page: HashMap<usize, usize> = HashMap::new();
        let mut todo = HashMap::new();
        for Located { page, section } in sections {
            for passage in &self.sections[&section.key] {
                if !self.rows.contains_key(&passage.key) {
                    *missing_in_page.entry(*page).or_default() += 1;
                    let text = section.text.get(passage.place.clone()).unwrap_or("");
                    todo.entry(passage.key)
                        .or_insert((*page, &section.names, text));
                }
            }
        }
        // Pages with a small change first: a page that changes everywhere, again
        // and again, must not keep the others waiting.
        let mut todo: Vec<_> = todo.into_iter().collect();
        todo.sort_unstable_by_key(|(key, (page, ..))| (missing_in_page[page], *page, *key));
        todo.truncate(limits.passages);
        let mut done = 0;
        side_by_side(
            &todo,
            limits.threads,
            limits.until,
            || model.runner(),
            |runner, (key, (_, names, text))| Ok((*key, runner.passage(names, text)?)),
            |(key, vector)| {
                self.insert(key, vector)?;
                done += 1;
                each(self, done, todo.len())
            },
        )
    }

    /// For each page its passage nearest to the vector of a search, if it has any
    /// with a vector.
    pub fn nearest(&self, pages: usize, sections: &[Located], query: &[f32]) -> Vec<Option<Near>> {
        let mut nearest: Vec<Option<Near>> = (0..pages).map(|_| None).collect();
        for Located { page, section } in sections {
            for passage in self.sections.get(&section.key).into_iter().flatten() {
                let Some(vector) = self.get(&passage.key).filter(|v| v.len() == query.len()) else {
                    continue;
                };
                let similarity = vector.iter().zip(query).map(|(a, b)| a * b).sum::<f32>();
                let best = nearest[*page].as_ref();
                // A damaged file may hold any number and any place.
                if section.text.get(passage.place.clone()).is_none() {
                    continue;
                }
                if similarity > best.map_or(f32::NEG_INFINITY, |b| b.similarity) {
                    let Range { start, end } = passage.place;
                    nearest[*page] = Some(Near {
                        similarity,
                        section: section.start..section.start + section.text.len(),
                        place: section.start + start..section.start + end,
                    });
                }
            }
        }
        nearest
    }
}

/// Works on items on several threads, and hands over the results on this one.
/// Begins no item after `until`, or once anything has failed.
fn side_by_side<T: Sync, R: Send, S>(
    items: &[T],
    threads: usize,
    until: Option<Instant>,
    start: impl Fn() -> S + Sync,
    work: impl Fn(&S, &T) -> Result<R, String> + Sync,
    mut done: impl FnMut(R) -> Result<(), String>,
) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (send, results) = mpsc::channel();
        for _ in 0..threads.min(items.len()) {
            let send = send.clone();
            let (next, start, work) = (&next, &start, &work);
            scope.spawn(move || {
                let state = start();
                while until.is_none_or(|until| Instant::now() < until) {
                    let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let result = work(&state, item);
                    let failed = result.is_err();
                    // Nobody listens any more after a failure elsewhere.
                    if send.send(result).is_err() || failed {
                        break;
                    }
                }
            });
        }
        drop(send);
        results.into_iter().try_for_each(|result| done(result?))
    })
}

/// The right to add vectors. Only one process has it at a time.
pub struct Builder {
    store: Store,
    _lock: File,
}

impl Builder {
    pub fn is_at_work(git_dir: &Path) -> bool {
        is_locked(git_dir, LOCK)
    }

    pub fn start(git_dir: &Path) -> Result<Self, Blocked> {
        let store = Store::open(git_dir, true).ok_or(Blocked::NoPlace)?;
        let lock = store.lock_file(LOCK)?;
        Ok(Self { store, _lock: lock })
    }

    /// Saves the vectors, without most of those that these sections do not need.
    pub fn save(&self, vectors: &mut Vectors, sections: &[Located], spare: usize) -> Option<()> {
        vectors.prune(sections, spare);
        self.write(vectors)
    }

    pub fn write(&self, vectors: &Vectors) -> Option<()> {
        self.store.write(FILE, FORMAT, &vectors.to_bytes()?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::corpus::digest;
    use super::*;

    fn page(path: &str, text: &str) -> Page {
        Page {
            path: path.into(),
            text: text.into(),
            digest: digest(text.as_bytes()),
            nav: vec![],
            raw: false,
        }
    }

    /// Vectors as `fill` would make them, with one passage for each section.
    fn vectors(sections: &[Located]) -> Vectors {
        let mut vectors = Vectors::default();
        for (i, Located { section, .. }) in sections.iter().enumerate() {
            let passage = Passage {
                place: 0..section.text.len(),
                key: section.key,
            };
            vectors.sections.insert(section.key, vec![passage]);
            vectors.insert(section.key, vec![i as f32, 1.0]).unwrap();
        }
        vectors
    }

    #[test]
    fn a_saved_file_gives_the_same_vectors_and_a_damaged_one_never_a_panic() {
        let pages = [
            page("a.md", "# Pump\nBehind the wall.\n## Größe\nzwölf\n"),
            page("b.md", "# Tap\n"),
        ];
        let sections = locate(&pages);
        assert_eq!(sections.len(), 3);
        let bytes = vectors(&sections).to_bytes().unwrap();
        let near = |bytes: &[u8]| {
            let vectors = Vectors::from_bytes(bytes)?;
            vectors.count(&sections);
            let near = vectors.nearest(pages.len(), &sections, &[1.0, 0.0]);
            for (near, page) in near.iter().zip(&pages) {
                let near = near.as_ref();
                assert!(near.is_none_or(|n| page.text.get(n.place.clone()).is_some()));
            }
            Some(
                near.iter()
                    .flatten()
                    .map(|n| n.similarity)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(near(&bytes), Some(vec![1.0, 2.0]));
        for i in 0..bytes.len() {
            assert_eq!(near(&bytes[..i]), None);
            for value in [0, 1, 0x7f, 0xff] {
                let mut bytes = bytes.clone();
                bytes[i] = value;
                near(&bytes);
            }
        }
    }

    #[test]
    fn a_vector_belongs_to_a_text_and_its_names_not_to_a_page() {
        let old = [page("a.md", "# Pump\nold\n## One\nsame\n")];
        let vectors = vectors(&locate(&old));
        let missing = |path: &str, text: &str| {
            let pages = [page(path, text)];
            vectors.count(&locate(&pages)).missing
        };
        assert_eq!(missing("a.md", "# Pump\nold\n## One\nsame\n"), 0);
        assert_eq!(missing("renamed.md", "# Pump\nold\n## One\nsame\n"), 0);
        assert_eq!(missing("a.md", "# Pump\nnew\n## One\nsame\n"), 1);
        assert_eq!(missing("a.md", "# Pump\nold\n## Two\nsame\n"), 1);
        assert_eq!(missing("a.md", "# Valve\nold\n## One\nsame\n"), 2);
    }

    #[test]
    fn vectors_no_longer_needed_are_kept_up_to_a_limit() {
        let texts = |n: usize| -> Vec<_> {
            let page = |i| page(&format!("{i}.md"), &format!("text {i}"));
            (0..n).map(page).collect()
        };
        let all = texts(10);
        for (left, spare, expected) in [(8, 25, 10), (7, 25, 7), (8, 0, 8), (10, 0, 10)] {
            let mut vectors = vectors(&locate(&all));
            let some = texts(left);
            let sections = locate(&some);
            vectors.prune(&sections, spare);
            assert_eq!(vectors.rows.len(), expected);
            assert_eq!(vectors.sections.len(), expected);
            for (i, near) in vectors
                .nearest(left, &sections, &[1.0, 0.0])
                .iter()
                .enumerate()
            {
                assert_eq!(near.as_ref().unwrap().similarity, i as f32);
            }
        }
    }

    #[test]
    fn a_file_has_room_for_a_limited_number() {
        let mut vectors = Vectors::default();
        vectors.insert([0; 16], vec![0.0; 384]).unwrap();
        assert!(vectors.has_room_for(80_000));
        assert!(!vectors.has_room_for(90_000));
        assert!(!vectors.has_room_for(usize::MAX - 1));
    }

    #[test]
    fn a_failure_stops_the_others_and_time_can_run_out() {
        let items: Vec<_> = (0..10_000).collect();
        let sum = |until, fail: usize| {
            let mut sum = 0;
            let work = |_: &(), i: &usize| if *i == fail { Err("no".into()) } else { Ok(*i) };
            let done = side_by_side(
                &items,
                3,
                until,
                || (),
                work,
                |i| {
                    sum += i;
                    Ok(())
                },
            );
            (done, sum)
        };
        assert_eq!(sum(None, usize::MAX), (Ok(()), 49_995_000));
        assert_eq!(sum(None, 5).0, Err("no".to_string()));
        assert_eq!(sum(Some(Instant::now()), usize::MAX), (Ok(()), 0));
    }
}
