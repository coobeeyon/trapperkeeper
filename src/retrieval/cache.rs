//! Saved indexes of a wiki's pages, so that a search redoes only changed pages.
//!
//! This is derived data: it may be missing, old, damaged or impossible to write,
//! and a search then builds what it lacks and gives the same results. An index is
//! only ever used for a page whose bytes, read in this very search, have the
//! SHA-256 digest it was saved under. File times and sizes play no part.
//!
//! One file per wiki lives in the Git directory of the wiki's worktree. Git does
//! not track or list it there, and it goes away with the worktree. It is written again
//! when the pages differ from those in it, and then holds the present ones only.
//!
//! The file is a SHA-256 checksum, over `format()` and all that follows, and then
//! blocks: the page digest in hexadecimal, the kind of data, its length, the data.
//! Data of another kind for the same pages, such as a vector for each passage, can
//! become blocks of its own.
use super::{corpus::Page, index::Index};
use rustix::fs::{
    flock, mkdirat, open, openat, renameat, unlinkat, AtFlags, FlockOperation, Mode, OFlags,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Increase this when `Index` changes, be it the layout or which terms a text has.
pub const FORMAT: u32 = 1;
const FOLDER: &str = "trk-cache";
const FILE: &str = "search";
const NEW_FILE: &str = "search.new";
/// A larger file is neither written nor read. Indexes take about 70% of the space
/// of the pages, of which a search reads at most 64 MiB.
const FILE_LIMIT: usize = 128 * 1024 * 1024;

const CHECKSUM: usize = 32;
const PAGE_DIGEST: usize = 64;
/// Kind of data in a block: the page's `Index`.
const WORDS: u32 = 1;

/// Everything that decides what an index holds, besides the page. Newer Unicode
/// tables may split or lowercase a text differently.
fn format() -> String {
    format!("trk {FORMAT} {:?}\n", char::UNICODE_VERSION)
}

fn checksum(blocks: &[u8]) -> [u8; CHECKSUM] {
    let hash = Sha256::new().chain_update(format());
    hash.chain_update(blocks).finalize().into()
}

/// The index of each page, saved or new. Saves them if they are not what the
/// cache holds. Nothing that goes wrong with the cache is an error.
pub fn indexes(git_dir: Option<&Path>, pages: &[Page]) -> Vec<Index> {
    let file = git_dir.and_then(read).unwrap_or_default();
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
        write(git_dir, pages, &indexes);
    }
    indexes
}

/// Opens the cache folder if nobody else can have put anything there.
fn folder(git_dir: &Path, create: bool) -> Option<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let parent = open(git_dir, flags, Mode::empty()).ok()?;
    if create {
        // Fails if it is there already, which is fine.
        let _ = mkdirat(&parent, FOLDER, Mode::RWXU);
    }
    let folder = openat(&parent, FOLDER, flags | OFlags::NOFOLLOW, Mode::empty()).ok()?;
    private(folder.into())
}

fn private(file: File) -> Option<File> {
    let meta = file.metadata().ok()?;
    let mine = meta.uid() == rustix::process::geteuid().as_raw();
    (mine && meta.mode() & 0o077 == 0).then_some(file)
}

/// The blocks of the cache file, if it is intact and of this format.
fn read(git_dir: &Path) -> Option<Vec<u8>> {
    let file = openat(
        folder(git_dir, false)?,
        FILE,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let mut file = private(file.into())?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > FILE_LIMIT as u64 {
        return None;
    }
    let mut expected = [0; CHECKSUM];
    file.read_exact(&mut expected).ok()?;
    let mut blocks = Vec::with_capacity(meta.len() as usize);
    file.take(FILE_LIMIT as u64).read_to_end(&mut blocks).ok()?;
    (checksum(&blocks) == expected).then_some(blocks)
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

/// Replaces the cache file as a whole, so that a reader sees the old one or the
/// new one. Does nothing if another search is writing.
fn write(git_dir: &Path, pages: &[Page], indexes: &[Index]) -> Option<()> {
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
        if CHECKSUM + blocks.len() > FILE_LIMIT {
            return None;
        }
    }
    let folder = folder(git_dir, true)?;
    // The system drops the lock when the process ends, however it ends.
    flock(&folder, FlockOperation::NonBlockingLockExclusive).ok()?;
    // Left by a search that was stopped while writing.
    let _ = unlinkat(&folder, NEW_FILE, AtFlags::empty());
    let file = openat(
        &folder,
        NEW_FILE,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .ok()?;
    let mut file = File::from(file);
    // Not synced to disk: the checksum exposes what a power cut leaves behind.
    let saved = file
        .write_all(&checksum(&blocks))
        .and_then(|()| file.write_all(&blocks))
        .is_ok()
        && renameat(&folder, NEW_FILE, &folder, FILE).is_ok();
    if !saved {
        let _ = unlinkat(&folder, NEW_FILE, AtFlags::empty());
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::super::{corpus::digest, tests::HANDLED};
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
