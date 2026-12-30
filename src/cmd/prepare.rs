use super::wiki;
use crate::retrieval::{corpus, meaning};
use clap::Args;
use std::collections::BTreeSet;

/// The share of the machine that is taken unless the user says otherwise.
const THREADS: usize = 4;

#[derive(Args)]
pub struct Prepare {
    /// Passages to work on side by side [default: half the processors, at most 4]
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
    pub threads: Option<u8>,
    #[command(flatten)]
    pub model: wiki::ModelOption,
}

pub fn run(args: Prepare) -> Result<(), String> {
    let model = args.model.folder().ok_or(
        "no model configured; set `git config --local trk.modelDir /path/to/folder`, TRK_MODEL_DIR or --model-dir",
    )??;
    let (cfg, root) = wiki::locate()?;
    let git_dir = wiki::git_dir(&root).ok_or("the wiki is not in a Git worktree")?;
    let ignored = wiki::ignored(&cfg, &root).unwrap_or_else(|_| BTreeSet::new());
    let corpus = corpus::load(&root, &ignored)?;
    // Searches and other work come first.
    let _ = rustix::process::nice(10);
    let threads = args
        .threads
        .map_or(THREADS.min(meaning::cores() / 2).max(1), usize::from);
    let done = meaning::prepare(&model, &git_dir, &corpus.pages, threads)?;
    println!("{done}");
    Ok(())
}
