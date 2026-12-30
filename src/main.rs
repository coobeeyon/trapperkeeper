mod cmd;
mod config;
mod git;
mod retrieval;
mod telemetry;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "trk", about = "LLM-maintained wiki for codebases")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize trapperkeeper in this repo
    Init {
        /// Store the wiki as a committed directory at PATH instead of
        /// on the `trapperkeeper` orphan branch.
        #[arg(long, value_name = "PATH")]
        in_tree: Option<PathBuf>,
        /// Adopt an existing wiki directory (requires --in-tree). Skips
        /// writing skeleton files that already exist; still sets up the
        /// config, .gitignore, and .gitattributes entries.
        #[arg(long, requires = "in_tree")]
        adopt: bool,
    },
    /// Wire hooks into supported coding-agent configs
    Setup {
        #[command(subcommand)]
        target: SetupTarget,
    },
    /// Output wiki context for agent hook injection
    Prime,
    /// Retrieve bounded, cited passages from this repository's wiki
    Find(cmd::find::Find),
    /// Prepare the wiki for search by meaning, which `find` uses if a model is configured
    Prepare(cmd::prepare::Prepare),
    /// Record a usefulness judgment for a logged search
    Feedback(telemetry::Feedback),
    /// Summarize local retrieval telemetry (JSON, no raw queries)
    Telemetry(telemetry::Report),
}

#[derive(Subcommand)]
enum SetupTarget {
    /// Configure Claude Code hooks and permissions
    Claude,
    /// Configure Codex hooks and rules
    Codex,
}

fn main() {
    let cli = Cli::parse();

    let result = match cli.command {
        Command::Init { in_tree, adopt } => cmd::init::run(in_tree, adopt),
        Command::Setup { target } => match target {
            SetupTarget::Claude => cmd::setup_claude::run(),
            SetupTarget::Codex => cmd::setup_codex::run(),
        },
        Command::Prime => cmd::prime::run(),
        Command::Find(args) => std::process::exit(cmd::find::run(args)),
        Command::Prepare(args) => cmd::prepare::run(args),
        Command::Feedback(args) => telemetry::feedback(args),
        Command::Telemetry(args) => telemetry::report(args),
    };

    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
