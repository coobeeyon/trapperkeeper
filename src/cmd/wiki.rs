//! Finding the wiki and the model that the commands use.
use crate::{config, git};
use clap::Args;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Args)]
pub struct ModelOption {
    /// Folder with the model for search by meaning (or TRK_MODEL_DIR / git trk.modelDir)
    #[arg(long)]
    pub model_dir: Option<PathBuf>,
}

impl ModelOption {
    /// The configured folder, or None without one. An empty setting is none, and
    /// overrides those after it.
    pub fn folder(&self) -> Option<Result<PathBuf, String>> {
        let folder = self
            .model_dir
            .clone()
            .or_else(|| std::env::var_os("TRK_MODEL_DIR").map(PathBuf::from))
            .or_else(|| {
                // Git expands a "~/" at the start.
                let folder = git::git(&["config", "--type=path", "--get", "trk.modelDir"]);
                folder.ok().map(PathBuf::from)
            })
            .filter(|folder| !folder.as_os_str().is_empty())?;
        Some(if folder.is_absolute() {
            Ok(folder)
        } else {
            Err("the folder of the model must be an absolute path".into())
        })
    }
}

/// The configuration of this repository's wiki and its folder.
pub fn locate() -> Result<(config::Config, PathBuf), String> {
    let cfg = config::load()?.ok_or("wiki not initialized; no files searched")?;
    let repo = PathBuf::from(git::git(&["rev-parse", "--show-toplevel"])?)
        .canonicalize()
        .map_err(|_| "repository unavailable")?;
    if cfg.wiki_path().is_absolute()
        || cfg
            .wiki_path()
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("configured wiki must be a contained repository-relative path".into());
    }
    let root = repo
        .join(cfg.wiki_path())
        .canonicalize()
        .map_err(|_| "configured wiki unavailable")?;
    if !root.starts_with(&repo) {
        return Err("configured wiki resolves outside the repository".into());
    }
    Ok((cfg, root))
}

/// The Git directory of the worktree that the wiki is in.
pub fn git_dir(root: &Path) -> Option<PathBuf> {
    git_at(root, &["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)
}

pub fn git_at(root: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}
/// Files and folders below an in-tree wiki that its repository's .gitignore files
/// leave out, such as build output. An orphan-branch wiki has none: its folder
/// holds nothing but the wiki.
pub fn ignored(cfg: &config::Config, root: &Path) -> Result<BTreeSet<PathBuf>, String> {
    if cfg.mode == config::Mode::Orphan {
        return Ok(BTreeSet::new());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--others", "--ignored", "--directory"])
        .args(["--exclude-per-directory=.gitignore", "--", "."])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let paths = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
    let paths = paths.map(|p| PathBuf::from(OsStr::from_bytes(p.strip_suffix(b"/").unwrap_or(p))));
    // "." means that the whole wiki is ignored. It is still the wiki.
    Ok(paths.filter(|p| p != Path::new(".")).collect())
}
