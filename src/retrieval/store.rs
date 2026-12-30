//! Files with derived data in the Git directory of the wiki's worktree. Git does
//! not track or list them there, and they go away with the worktree.
//!
//! A file is a SHA-256 checksum, over a description of its format and all that
//! follows, and then the data. Any of them may be missing, old, damaged or
//! impossible to write. That is never an error, only something to do again.
use rustix::fs::{
    flock, mkdirat, open, openat, renameat, unlinkat, AtFlags, FlockOperation, Mode, OFlags,
};
use rustix::io::Errno;
use rustix::process::{getrlimit, Resource};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const FOLDER: &str = "trk-cache";
/// A larger file is neither written nor read. What trk keeps about a page takes
/// up to one and a half times its size, and a search reads at most 64 MiB.
pub const FILE_LIMIT: usize = 128 * 1024 * 1024;
const CHECKSUM: usize = 32;

fn checksum(format: &str, data: &[u8]) -> [u8; CHECKSUM] {
    let hash = Sha256::new().chain_update(format);
    hash.chain_update(data).finalize().into()
}

/// The folder that holds the files.
pub struct Store(File);

impl Store {
    /// Opens the folder if nobody else can have put anything there.
    pub fn open(git_dir: &Path, create: bool) -> Option<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let parent = open(git_dir, flags, Mode::empty()).ok()?;
        if create {
            // Fails if it is there already, which is fine.
            let _ = mkdirat(&parent, FOLDER, Mode::RWXU);
        }
        let folder = openat(&parent, FOLDER, flags | OFlags::NOFOLLOW, Mode::empty()).ok()?;
        private(folder.into()).map(Self)
    }

    /// The data in a file, if it is intact and of this format.
    pub fn read(&self, name: &str, format: &str) -> Option<Vec<u8>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = openat(&self.0, name, flags, Mode::empty()).ok()?;
        let mut file = private(file.into())?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > FILE_LIMIT as u64 {
            return None;
        }
        let mut expected = [0; CHECKSUM];
        file.read_exact(&mut expected).ok()?;
        let mut data = Vec::with_capacity(meta.len() as usize);
        file.take(FILE_LIMIT as u64).read_to_end(&mut data).ok()?;
        (checksum(format, &data) == expected).then_some(data)
    }

    /// Replaces a file as a whole, so that a reader sees the old one or the new
    /// one. Only the holder of the lock that goes with the file may do this.
    pub fn write(&self, name: &str, format: &str, data: &[u8]) -> Option<()> {
        let size = CHECKSUM + data.len();
        // The system stops a program that writes more than it is allowed to.
        let allowed = getrlimit(Resource::Fsize).current;
        if size > FILE_LIMIT || allowed.is_some_and(|allowed| size as u64 > allowed) {
            return None;
        }
        let new = format!("{name}.new");
        // Left by one that was stopped while writing.
        let _ = unlinkat(&self.0, &new, AtFlags::empty());
        let mut file = self.create(&new, OFlags::EXCL)?;
        // Not synced to disk: the checksum exposes what a power cut leaves behind.
        let saved = file
            .write_all(&checksum(format, data))
            .and_then(|()| file.write_all(data))
            .is_ok()
            && renameat(&self.0, &new, &self.0, name).is_ok();
        if !saved {
            let _ = unlinkat(&self.0, &new, AtFlags::empty());
        }
        saved.then_some(())
    }

    fn create(&self, name: &str, flags: OFlags) -> Option<File> {
        let flags = flags | OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR).ok()?;
        Some(file.into())
    }

    /// Takes the lock on the folder unless somebody has it. The system drops it
    /// when the process ends, however it ends.
    pub fn lock(&self) -> Option<()> {
        flock(&self.0, FlockOperation::NonBlockingLockExclusive).ok()
    }

    /// The same with a lock of its own, held as long as the returned file is open.
    pub fn lock_file(&self, name: &str) -> Result<File, Blocked> {
        let file = self.create(name, OFlags::empty()).and_then(private);
        let file = file.ok_or(Blocked::NoPlace)?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(file),
            Err(Errno::WOULDBLOCK) => Err(Blocked::Busy),
            Err(_) => Err(Blocked::NoPlace),
        }
    }
}

/// Whether a process holds a lock of its own. Changes nothing.
pub fn is_locked(git_dir: &Path, name: &str) -> bool {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Store::open(git_dir, false)
        .and_then(|store| openat(&store.0, name, flags, Mode::empty()).ok())
        // Several can look at the same time.
        .is_some_and(|file| {
            flock(&file, FlockOperation::NonBlockingLockShared) == Err(Errno::WOULDBLOCK)
        })
}

/// Why a lock was not to be had.
#[derive(Debug, PartialEq, Eq)]
pub enum Blocked {
    /// Another process has it.
    Busy,
    /// Nothing can be saved here.
    NoPlace,
}

fn private(file: File) -> Option<File> {
    let meta = file.metadata().ok()?;
    let mine = meta.uid() == rustix::process::geteuid().as_raw();
    (mine && meta.mode() & 0o077 == 0).then_some(file)
}
