//! Bounded, descriptor-relative discovery and reads. Content cannot escape the wiki.
//!
//! Pages come from walking the wiki folder. index.md and toc.md only add hints
//! about pages, so losing either one never hides a page. A file that cannot be
//! searched is always counted and reported.
use pulldown_cmark::{Event, Parser, Tag};
use rustix::fs::{open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// Limit for everything one search reads. There is no separate limit per page:
/// when a wiki is larger than this, its largest files are the ones left out.
const CORPUS_LIMIT: usize = 64 * 1024 * 1024;
/// Limit for index.md and toc.md at the wiki root, which are parsed for links.
const NAVIGATION_FILE_LIMIT: usize = 4 * 1024 * 1024;
const PAGE_LIMIT: usize = 10_000;
const NAVIGATION_LINK_LIMIT: usize = 10_000;
/// Bounds on the walk itself, whatever kind of files it meets.
const WALK_ENTRY_LIMIT: usize = 100_000;
const WALK_DEPTH_LIMIT: usize = 16;
/// Warnings name this many files, and this much of each name.
const NAMED_IN_WARNINGS: usize = 3;
const NAME_CHARS: usize = 60;
const NAVIGATION: [&str; 2] = ["index.md", "toc.md"];
/// Where trk's layout keeps raw source material, as opposed to written pages.
const RAW_SOURCES: &str = "sources";

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub struct Reader {
    dir: File,
    /// Everything read so far, including files that were then rejected.
    bytes_read: Cell<usize>,
}

impl Reader {
    pub fn new(root: &Path) -> Result<Self, String> {
        if !root.is_absolute() {
            return Err("wiki root must be absolute".into());
        }
        let fd = open(
            "/",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|e| e.to_string())?;
        let mut dir: File = fd.into();
        for part in root.components() {
            match part {
                Component::RootDir => continue,
                Component::Normal(name) => {
                    dir = openat(
                        &dir,
                        name,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW,
                        Mode::empty(),
                    )
                    .map_err(|e| e.to_string())?
                    .into();
                }
                _ => return Err("wiki root must be canonical".into()),
            }
        }
        Ok(Self {
            dir,
            bytes_read: Cell::new(0),
        })
    }

    /// Opens a path below the root one component at a time, so that no
    /// symlink on the way is followed.
    fn open(&self, path: &Path, flags: OFlags) -> Result<File, String> {
        let parts: Vec<_> = path.components().collect();
        if parts.is_empty() || parts.iter().any(|c| !matches!(c, Component::Normal(_))) {
            return Err("not a relative contained path".into());
        }
        let mut file = self.dir.try_clone().map_err(|e| e.to_string())?;
        for (i, part) in parts.iter().enumerate() {
            let kind = if i + 1 < parts.len() {
                OFlags::DIRECTORY
            } else {
                flags
            };
            file = openat(
                &file,
                part.as_os_str(),
                OFlags::RDONLY | OFlags::NOFOLLOW | kind,
                Mode::empty(),
            )
            .map_err(|e| e.to_string())?
            .into();
        }
        Ok(file)
    }

    pub fn read(&self, path: &Path, limit: usize) -> Result<String, String> {
        let mut dir = self.open(path, OFlags::NONBLOCK)?;
        let before = dir.metadata().map_err(|e| e.to_string())?;
        if !before.is_file() {
            return Err("not a regular file".into());
        }
        if before.len() > limit as u64 {
            return Err(format!(
                "{} bytes is over the {limit}-byte limit",
                before.len()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if before.nlink() != 1 {
                return Err("hard-linked file excluded".into());
            }
        }
        let mut bytes = Vec::new();
        (&mut dir)
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        self.bytes_read.set(self.bytes_read.get() + bytes.len());
        let after = dir.metadata().map_err(|e| e.to_string())?;
        if bytes.len() > limit
            || before.len() != after.len()
            || before.modified().ok() != after.modified().ok()
        {
            return Err("file changed while reading or exceeded limit".into());
        }
        String::from_utf8(bytes).map_err(|_| "not UTF-8".into())
    }

    /// Every .md file under the wiki root, without following symlinks or
    /// entering hidden or ignored folders. A symlink that would have led to pages is
    /// reported, not silently missed.
    fn discover(&self, ignored: &BTreeSet<PathBuf>) -> Result<Discovery, String> {
        let mut found = Discovery::default();
        let mut entries = 0;
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            let at_root = folder.as_os_str().is_empty();
            let listed = if at_root {
                self.dir.try_clone().map_err(|e| e.to_string())
            } else {
                self.open(&folder, OFlags::DIRECTORY)
            }
            .and_then(|dir| Ok((Dir::read_from(&dir).map_err(|e| e.to_string())?, dir)));
            let (listing, dir) = match listed {
                Ok(listed) => listed,
                Err(e) if at_root => return Err(e),
                Err(e) => {
                    found.unlisted.push((format!("{}/", folder.display()), e));
                    continue;
                }
            };
            for entry in listing {
                entries += 1;
                if entries > WALK_ENTRY_LIMIT {
                    found.unlisted.push((
                        format!("files after the first {WALK_ENTRY_LIMIT}"),
                        "too many files".into(),
                    ));
                    return Ok(found);
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => {
                        found
                            .unlisted
                            .push((format!("{}/", folder.display()), e.to_string()));
                        break;
                    }
                };
                let name = OsStr::from_bytes(entry.file_name().to_bytes());
                if name.as_bytes().starts_with(b".") {
                    continue;
                }
                let path = folder.join(name);
                let stat = |flags| {
                    statat(&dir, name, flags).map(|s| (FileType::from_raw_mode(s.st_mode), s))
                };
                let kind = match entry.file_type() {
                    // Some filesystems do not report the type in the listing.
                    FileType::Unknown => {
                        stat(AtFlags::SYMLINK_NOFOLLOW).map_or(FileType::Unknown, |(kind, _)| kind)
                    }
                    kind => kind,
                };
                let is_page = path.extension().is_some_and(|e| e == "md");
                let always_read = path.starts_with(RAW_SOURCES)
                    || NAVIGATION.iter().any(|n| path == Path::new(n));
                if ignored.contains(&path) && !always_read {
                    if is_page || kind == FileType::Directory {
                        found.ignored.push(path);
                    }
                } else if kind == FileType::Directory {
                    if path.components().count() > WALK_DEPTH_LIMIT {
                        found
                            .unlisted
                            .push((format!("{}/", path.display()), "nested too deeply".into()));
                        continue;
                    }
                    folders.push(path);
                } else if is_page {
                    let size = stat(AtFlags::SYMLINK_NOFOLLOW)
                        .map_or(0, |(_, s)| u64::try_from(s.st_size).unwrap_or(0));
                    found.files.insert(path, size);
                } else if kind == FileType::Symlink
                    && stat(AtFlags::empty()).is_ok_and(|(kind, _)| kind == FileType::Directory)
                {
                    found.unlisted.push((
                        format!("{}/", path.display()),
                        "symlinked folder not followed".into(),
                    ));
                }
            }
        }
        Ok(found)
    }
}

#[derive(Default)]
struct Discovery {
    /// Pages with their sizes when listed.
    files: BTreeMap<PathBuf, u64>,
    /// Places the walk could not look into.
    unlisted: Vec<(String, String)>,
    /// Pages and folders passed over because Git ignores them.
    ignored: Vec<PathBuf>,
}

#[derive(Clone)]
pub struct Nav {
    pub file: String,
    pub line: usize,
    pub text: String,
    pub anchor: Option<String>,
    pub preference: usize,
}

pub struct Page {
    pub path: String,
    /// The text with `\r\n` line ends turned into `\n`. See `retrieval::lines`.
    pub text: String,
    /// SHA-256 of the file as it is.
    pub digest: String,
    /// Hints from index.md and toc.md. Often empty.
    pub nav: Vec<Nav>,
    /// Raw source material rather than a written page.
    pub raw: bool,
}

pub struct Corpus {
    pub pages: Vec<Page>,
    pub warnings: Vec<String>,
    pub excluded: usize,
    /// Pages and folders passed over because Git ignores them.
    pub ignored: Ignored,
    pub bytes: usize,
    pub candidates: usize,
    pub fingerprint: String,
}

// Decode before validating, so encoded traversal/separators receive the same policy.
fn destination(raw: &str) -> Option<(PathBuf, Option<String>)> {
    let mut bytes = Vec::new();
    let source = raw.as_bytes();
    let mut i = 0;
    while i < source.len() {
        if source[i] == b'%' {
            let pair = source.get(i + 1..i + 3)?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?);
            i += 3;
        } else {
            bytes.push(source[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.chars().any(|c| c.is_control()) || decoded.contains(['\\', ':', '?']) {
        return None;
    }
    let (name, anchor) = decoded
        .split_once('#')
        .map_or((decoded.as_str(), None), |(p, a)| (p, Some(a.to_string())));
    let path = PathBuf::from(name.strip_prefix("./").unwrap_or(name));
    if path.extension()?.to_str()? != "md"
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some((path, anchor))
}

/// A file name for a warning: the end of a long one, which tells most.
pub fn short_name(name: &str) -> String {
    let length = name.chars().count();
    if length <= NAME_CHARS {
        return name.into();
    }
    let end: String = name.chars().skip(length - NAME_CHARS).collect();
    format!("…{end}")
}

/// The first few items of a list for a warning, and how many more there are.
pub fn first_few(items: &[String]) -> String {
    let mut text = items[..items.len().min(NAMED_IN_WARNINGS)].join("; ");
    if items.len() > NAMED_IN_WARNINGS {
        text += &format!("; and {} more", items.len() - NAMED_IN_WARNINGS);
    }
    text
}

/// Pages and folders passed over because Git ignores them.
#[derive(Default)]
pub struct Ignored {
    pub count: usize,
    /// The first few of them.
    pub names: String,
}

impl std::fmt::Display for Ignored {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} ignored by Git", self.count)?;
        if !self.names.is_empty() {
            write!(f, " ({})", self.names)?;
        }
        Ok(())
    }
}

/// Files and folders left out of the search, with reasons.
#[derive(Default)]
struct Exclusions(Vec<String>);

impl Exclusions {
    fn add(&mut self, name: &str, reason: impl std::fmt::Display) {
        self.0.push(format!("{}: {reason}", short_name(name)));
    }
    fn warning(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| {
            format!(
                "{} files or folders not searched: {}",
                self.0.len(),
                first_few(&self.0)
            )
        })
    }
}

/// Entries in index.md and toc.md, by the page they point to.
type Hints = BTreeMap<PathBuf, Vec<Nav>>;

fn read_hints(name: &str, text: &str, hints: &mut Hints, corpus: &mut Corpus) {
    let mut previous_line = 0;
    let mut preference = 0;
    let line_starts: Vec<_> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut links = 0;
    let mut ignored = 0;
    for (event, range) in Parser::new(text).into_offset_iter() {
        let Event::Start(Tag::Link { dest_url, .. }) = event else {
            continue;
        };
        links += 1;
        if links > NAVIGATION_LINK_LIMIT {
            corpus.excluded += 1;
            corpus.warnings.push(format!(
                "PART OF {name} ROUTING IS LOST: links after the first {NAVIGATION_LINK_LIMIT} were not searched"
            ));
            break;
        }
        // Remote/source links are pointers, not part of the Markdown corpus.
        if dest_url.contains("://") || dest_url.starts_with('#') {
            continue;
        }
        let Some((path, anchor)) = destination(&dest_url) else {
            if dest_url.contains(".md") {
                ignored += 1;
            }
            continue;
        };
        let line = line_starts.partition_point(|&i| i <= range.start);
        let start = line_starts[line - 1];
        let end = line_starts.get(line).map_or(text.len(), |i| i - 1);
        if line != previous_line {
            preference = 0;
            previous_line = line;
        }
        if NAVIGATION.iter().any(|n| path == Path::new(n)) {
            continue;
        }
        if hints.len() >= PAGE_LIMIT && !hints.contains_key(&path) {
            ignored += 1;
            continue;
        }
        let entries = hints.entry(path).or_default();
        if entries.len() >= 64 || end - start > 4096 {
            ignored += 1;
            continue;
        }
        entries.push(Nav {
            file: name.into(),
            line,
            text: text[start..end].into(),
            anchor,
            preference,
        });
        preference += 1;
    }
    if ignored > 0 {
        corpus.excluded += ignored;
        corpus.warnings.push(format!(
            "{name}: {ignored} unsafe, overlong or repeated entries were ignored"
        ));
    }
}

/// Reads the wiki. `ignored` lists files and folders below the root that are not
/// pages unless index.md or toc.md links to them.
pub fn load(root: &Path, ignored: &BTreeSet<PathBuf>) -> Result<Corpus, String> {
    let reader = Reader::new(root)?;
    let mut corpus = Corpus {
        pages: vec![],
        warnings: vec![],
        excluded: 0,
        ignored: Ignored::default(),
        bytes: 0,
        candidates: 0,
        fingerprint: String::new(),
    };
    let mut discovery = reader.discover(ignored)?;
    discovery.ignored.sort();
    corpus.ignored = Ignored {
        count: discovery.ignored.len(),
        names: first_few(
            &discovery
                .ignored
                .iter()
                .map(|path| short_name(&path.to_string_lossy()))
                .collect::<Vec<_>>(),
        ),
    };
    let mut exclusions = Exclusions::default();
    for (place, reason) in &discovery.unlisted {
        exclusions.add(place, reason);
    }
    if discovery.files.is_empty() {
        let reasons = exclusions
            .warning()
            .map_or(String::new(), |w| format!("; {w}"));
        return Err(format!(
            "wiki folder has no .md files to search, {}{reasons}",
            corpus.ignored
        ));
    }
    let mut hints = Hints::new();
    let mut fingerprints = String::new();
    for name in NAVIGATION {
        // An absent file is a choice, not a fault: search does not need it.
        if discovery.files.remove(Path::new(name)).is_none() {
            continue;
        }
        match reader.read(Path::new(name), NAVIGATION_FILE_LIMIT) {
            Ok(text) => {
                fingerprints.push_str(&digest(text.as_bytes()));
                read_hints(name, &text, &mut hints, &mut corpus);
            }
            Err(reason) => {
                corpus.excluded += 1;
                corpus.warnings.push(format!(
                    "ALL {name} ROUTING IS LOST: {name} was not read ({reason}). Its search phrases were not used; pages are still searched"
                ));
            }
        }
    }
    // A linked file the walk did not list is missing or hidden: try it, so that
    // a broken entry is reported.
    for path in hints.keys() {
        discovery.files.entry(path.clone()).or_default();
    }
    // Smallest first, so that a wiki over the limit loses as few files as
    // possible, and raw source material last, so that it never costs a page.
    let mut files: Vec<_> = discovery
        .files
        .into_iter()
        .map(|(path, size)| (path.starts_with(RAW_SOURCES), size, path))
        .collect();
    files.sort();
    corpus.candidates = files.len();
    for (raw, size, path) in files {
        let name = path.to_string_lossy().into_owned();
        if corpus.pages.len() >= PAGE_LIMIT {
            exclusions.add(&name, format!("over the {PAGE_LIMIT}-page limit"));
            continue;
        }
        let remaining = CORPUS_LIMIT.saturating_sub(reader.bytes_read.get());
        if size > remaining as u64 {
            exclusions.add(&name, format!("over the {CORPUS_LIMIT}-byte total limit"));
            continue;
        }
        let text = match reader.read(&path, remaining) {
            Ok(text) => text,
            Err(reason) => {
                exclusions.add(&name, reason);
                continue;
            }
        };
        corpus.pages.push(Page {
            path: name,
            digest: digest(text.as_bytes()),
            text: if text.contains('\r') {
                text.replace("\r\n", "\n")
            } else {
                text
            },
            nav: hints.remove(&path).unwrap_or_default(),
            raw,
        });
    }
    corpus.pages.sort_by(|a, b| a.path.cmp(&b.path));
    for page in &corpus.pages {
        fingerprints.push_str(&page.path);
        fingerprints.push_str(&page.digest);
    }
    corpus.bytes = reader.bytes_read.get();
    corpus.excluded += exclusions.0.len();
    corpus.warnings.extend(exclusions.warning());
    corpus.fingerprint = digest(fingerprints.as_bytes());
    Ok(corpus)
}
