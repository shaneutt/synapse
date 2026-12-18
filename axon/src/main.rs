#![deny(unsafe_code)]
//! Axon CLI: the Synapse build tool binary.

use std::{ffi::OsString, path::PathBuf, process::Command};

use axon::{build, project};
use clap::{Parser, Subcommand};

// ---------------------------------------------------------------------------
// CLI Types
// ---------------------------------------------------------------------------

/// The Synapse build tool.
#[derive(Parser)]
#[command(name = "axon", version, about = "Synapse build tool")]
struct Cli {
    /// The subcommand to execute.
    #[command(subcommand)]
    command: Cmd,
}

/// Axon subcommands.
#[derive(Subcommand)]
enum Cmd {
    /// Compile the project to a binary.
    Build {
        /// Disable LLM fallback for intent expansion.
        #[arg(long)]
        no_llm: bool,
        /// Force a full rebuild, ignoring the cache.
        #[arg(long)]
        force: bool,
    },
    /// Type-check without compiling.
    Check {
        /// Disable LLM fallback for intent expansion.
        #[arg(long)]
        no_llm: bool,
    },
    /// Run Intent examples, filter properties or application cases.
    Test {
        /// Disable LLM fallback for intent expansion.
        #[arg(long)]
        no_llm: bool,
    },
    /// Expand a `.intent` file to `.synapse` source.
    Expand {
        /// Path to the `.intent` file.
        file: PathBuf,
        /// Disable LLM fallback (template-only).
        #[arg(long)]
        no_llm: bool,
    },
    /// Scaffold a new Synapse project.
    New {
        /// The project name.
        name: String,
    },
    /// Build and run the project.
    Run {
        /// Arguments for the application. Use `--` before application flags.
        #[arg(trailing_var_arg = true)]
        args: Vec<OsString>,
        /// Disable LLM fallback for intent expansion.
        #[arg(long)]
        no_llm: bool,
        /// Force a full rebuild, ignoring the cache.
        #[arg(long)]
        force: bool,
    },
}

// ---------------------------------------------------------------------------
// Entrypoint
// ---------------------------------------------------------------------------

#[allow(clippy::print_stderr)]
fn main() {
    let cli = Cli::parse();
    if let Err(e) = run(cli.command) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Subcommand Dispatch
// ---------------------------------------------------------------------------

/// Dispatches to the appropriate subcommand.
#[allow(clippy::print_stdout, clippy::print_stderr)]
fn run(cmd: Cmd) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        Cmd::Build { no_llm, force } => {
            let dir = std::env::current_dir()?;
            let config = project::load_config(&dir)?;
            build::build(&dir, &config, !no_llm, force)
        },
        Cmd::Check { no_llm } => {
            let dir = std::env::current_dir()?;
            let config = project::load_config(&dir)?;
            build::check_only(&dir, &config, !no_llm)
        },
        Cmd::Test { no_llm } => {
            let dir = std::env::current_dir()?;
            let config = project::load_config(&dir)?;
            let count = build::test(&dir, &config, !no_llm)?;
            let suffix = if count == 1 { "" } else { "s" };
            eprintln!("{count} example{suffix} passed");
            Ok(())
        },
        Cmd::Expand { file, no_llm } => {
            let synapse = build::expand_intent_file(&file, !no_llm)?;
            print!("{synapse}");
            Ok(())
        },
        Cmd::New { name } => {
            project::scaffold(std::path::Path::new(&name))?;
            eprintln!("created project: {name}");
            Ok(())
        },
        Cmd::Run { args, no_llm, force } => {
            let dir = std::env::current_dir()?;
            let config = project::load_config(&dir)?;
            build::build(&dir, &config, !no_llm, force)?;

            let bin = build::binary_path(&dir, &config.project.name);
            let status = Command::new(&bin).args(args).status()?;
            std::process::exit(status.code().unwrap_or(1));
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_distinguishes_build_options_from_program_arguments() {
        let cli = Cli::try_parse_from(["axon", "run", "--no-llm", "--", "--force", "two words"]).unwrap();
        let Cmd::Run { args, no_llm, force } = cli.command else {
            panic!("expected run")
        };
        assert!(no_llm);
        assert!(!force);
        assert_eq!(args, ["--force", "two words"]);
    }
}
