//! Saved indexes of a wiki's pages, so that a search redoes only changed pages.
//!
//! This is derived data: it may be missing, old, damaged or impossible to write,
//! and a search then builds what it lacks and gives the same results. An index is
//! only ever used for a page whose bytes, read in this very search, have the
//! SHA-256 digest it was saved under. File times and sizes play no part.
//!
//! The file is written again when the pages differ from those in it, and then
//! holds the present ones only. It is a list of blocks: the page digest in
//! hexadecimal, the kind of data, its length, the data. Vectors have a file of
//! their own, because they take minutes to make: see `vectors`.
use super::{
    corpus::{digest, Page},
    index::Index,
    store::Store,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Increase this when the layout of the blocks changes.
pub const FORMAT: u32 = 1;
const FILE: &str = "search";
const PAGE_DIGEST: usize = 64;
/// Kind of data in a block: the page's `Index`.
const WORDS: u32 = 1;
/// The code that decides which terms a text has and how an `Index` holds them.
/// An index made by any other version of it is not used.
const CODE: [&[u8]; 2] = [include_bytes!("words.rs"), include_bytes!("index.rs")];

/// Everything that decides what an index holds, besides the page. Newer Unicode
/// tables may split or lowercase a text differently.
fn format(code: [&[u8]; 2]) -> String {
    let [words, index] = code.map(digest);
    format!("trk {FORMAT} {words} {index} {:?}\n", char::UNICODE_VERSION)
}

/// The index of each page, saved or new. Saves them if they are not what the
/// cache holds. Nothing that goes wrong with the cache is an error.
pub fn indexes(git_dir: Option<&Path>, pages: &[Page]) -> Vec<Index> {
    let format = format(CODE);
    let store = git_dir.and_then(|dir| Store::open(dir, false));
    let file = store.and_then(|store| store.read(FILE, &format));
    let file = file.unwrap_or_default();
    let mut saved = blocks(&file).unwrap_or_default();
    let mut changed = false;
    let indexes: Vec<_> = pages
        .iter()
        .map(|page| match saved.get(page.digest.as_bytes()) {
            Some(bytes) => Index::from_bytes(bytes.to_vec()),
            None => {
                changed = true;
                Index::new(&page.text)
            }
        })
        .collect();
    for page in pages {
        saved.remove(page.digest.as_bytes());
    }
    // Text of a deleted page must not stay behind either.
    changed |= !saved.is_empty();
    if let (true, Some(git_dir)) = (changed, git_dir) {
        write(git_dir, &format, pages, &indexes);
    }
    indexes
}

/// The indexes in the file by page digest.
fn blocks(mut file: &[u8]) -> Option<HashMap<&[u8], &[u8]>> {
    let mut found = HashMap::new();
    while !file.is_empty() {
        let (digest, rest) = file.split_at_checked(PAGE_DIGEST)?;
        let (kind, rest) = rest.split_first_chunk()?;
        let (length, rest) = rest.split_first_chunk()?;
        let (data, rest) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        if u32::from_le_bytes(*kind) == WORDS {
            found.insert(digest, data);
        }
        file = rest;
    }
    Some(found)
}

/// Saves the indexes. Does nothing if another search is writing.
fn write(git_dir: &Path, format: &str, pages: &[Page], indexes: &[Index]) -> Option<()> {
    let mut blocks = vec![];
    let mut written = HashSet::new();
    for (page, index) in pages.iter().zip(indexes) {
        if written.insert(&page.digest) {
            let data = index.as_bytes();
            blocks.extend(page.digest.as_bytes());
            blocks.extend(WORDS.to_le_bytes());
            blocks.extend(u32::try_from(data.len()).ok()?.to_le_bytes());
            blocks.extend(data);
        }
    }
    let store = Store::open(git_dir, true)?;
    store.lock()?;
    store.write(FILE, format, &blocks)
}

#[cfg(test)]
mod tests {
    use super::super::{store::FOLDER, tests::HANDLED};
    use super::*;

    fn page(text: &str) -> Page {
        Page {
            path: String::new(),
            text: text.into(),
            digest: digest(text.as_bytes()),
            nav: vec![],
            raw: false,
        }
    }

    /// Bytes of text gone through to index these pages.
    fn work(git_dir: &Path, pages: &[Page]) -> usize {
        HANDLED.with(|n| n.set(0));
        let indexes = indexes(Some(git_dir), pages);
        let work = HANDLED.with(|n| n.get());
        for (page, index) in pages.iter().zip(&indexes) {
            assert_eq!(index.as_bytes(), Index::new(&page.text).as_bytes());
        }
        work
    }

    #[test]
    fn only_changed_pages_are_redone_and_only_present_pages_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (page("alpha"), page("bravo one"), page("charlie"));
        let old = [a, b, c, page("alpha")];
        assert!(work(dir.path(), &old) > 0);
        assert_eq!(work(dir.path(), &old), 0);
        let [a, _, c, _] = old;
        assert_eq!(work(dir.path(), &[a, page("bravo two"), c]), 8);
        let file = dir.path().join(FOLDER).join(FILE);
        let holds = |word: &str| {
            let bytes = std::fs::read(&file).unwrap();
            bytes.windows(word.len()).any(|w| w == word.as_bytes())
        };
        assert!(holds("alpha") && holds("two") && !holds("one"));
        // A removed page goes too, though nothing had to be indexed.
        assert_eq!(work(dir.path(), &[page("alpha")]), 0);
        assert!(holds("alpha") && !holds("two") && !holds("charlie"));
    }

    /// If this fails because something moved to another file, add that file to
    /// `CODE`. Otherwise searches would use indexes that no longer fit.
    #[test]
    fn an_index_made_by_other_code_is_not_used() {
        let [words, index] = CODE;
        for (code, parts) in [
            (words, &["STOP_WORDS", "lower", "tokens", "each_term"][..]),
            (index, &["new", "find", "decode"][..]),
        ] {
            let code = std::str::from_utf8(code).unwrap();
            for part in parts {
                let defined = [
                    format!("fn {part}("),
                    format!("fn {part}<"),
                    format!("const {part}:"),
                ];
                assert!(defined.iter().any(|d| code.contains(d)), "{part}");
            }
        }
        let edited = String::from_utf8(words.to_vec())
            .unwrap()
            .replace("\"should\", ", "");
        assert_ne!(edited.as_bytes(), words);
        assert_ne!(format([edited.as_bytes(), index]), format(CODE));

        let dir = tempfile::tempdir().unwrap();
        let pages = [page("alpha")];
        assert!(work(dir.path(), &pages) > 0);
        assert_eq!(work(dir.path(), &pages), 0);
        let indexes = [Index::new("something else")];
        write(
            dir.path(),
            &format([edited.as_bytes(), index]),
            &pages,
            &indexes,
        )
        .unwrap();
        assert!(work(dir.path(), &pages) > 0);
    }

    #[test]
    fn blocks_of_another_kind_are_passed_over() {
        let mut file = vec![];
        for (kind, data) in [(WORDS + 1, "vector"), (WORDS, "words")] {
            file.extend(digest(b"page").as_bytes());
            file.extend(kind.to_le_bytes());
            file.extend((data.len() as u32).to_le_bytes());
            file.extend(data.as_bytes());
        }
        let found = blocks(&file).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[digest(b"page").as_bytes()], b"words");
        assert!(blocks(&file[..file.len() - 1]).is_none());
    }
}
