#![deny(unsafe_code)]
//! Axon CLI: the Synapse build tool binary.

use std::{ffi::OsString, fs::File, io::Write as _, path::PathBuf, process::Command};

use axon::{build, project};
use clap::{Parser, Subcommand};
use intent::provider::{Attempt, Claude, Generation};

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

/// Evaluation metadata retained independently of the expansion result.
#[derive(serde::Serialize)]
struct Trace {
    /// Whether template matching was enabled.
    templates: bool,
    /// Whether the expander was allowed to invoke a provider.
    use_llm: bool,
    /// Whether the complete expansion passed its checks.
    success: bool,
    /// Chronological attempts, including retries.
    attempts: Vec<Attempt>,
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
        /// Request a specific Claude model.
        #[arg(long, conflicts_with = "no_llm")]
        model: Option<String>,
        /// Skip template matching.
        #[arg(long)]
        no_templates: bool,
        /// Always generate a new candidate.
        #[arg(long)]
        fresh: bool,
        /// Recheck and run the last passing expansion without generating code.
        #[arg(long, conflicts_with_all = ["fresh", "model", "no_llm", "no_templates"])]
        replay: bool,
    },
    /// Expand a `.intent` file to `.synapse` source.
    Expand {
        /// Path to the `.intent` file.
        file: PathBuf,
        /// Request a specific Claude model.
        #[arg(long, conflicts_with = "no_llm")]
        model: Option<String>,
        /// Skip template matching, including for supported operations.
        #[arg(long)]
        no_templates: bool,
        /// Write generation attempts to a new TOML file, even on failure.
        #[arg(long)]
        trace: Option<PathBuf>,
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
        Cmd::Test {
            no_llm,
            model,
            no_templates,
            fresh,
            replay,
        } => {
            let dir = std::env::current_dir()?;
            let config = project::load_config(&dir)?;
            let mode = if replay {
                build::TestMode::Replay
            } else if fresh {
                build::TestMode::Fresh
            } else {
                build::TestMode::Cached
            };
            let mut provider = Claude { model };
            let mut generation = Generation::new(!no_templates, (!no_llm && !replay).then_some(&mut provider));
            let count = build::test_with(&dir, &config, &mut generation, mode)?;
            let suffix = if count == 1 { "" } else { "s" };
            eprintln!("{count} example{suffix} passed");
            Ok(())
        },
        Cmd::Expand {
            file,
            model,
            no_llm,
            no_templates,
            trace,
        } => {
            let output = trace.map(File::create_new).transpose()?;
            let mut provider = Claude { model };
            let mut generation = Generation::new(!no_templates, (!no_llm).then_some(&mut provider));
            let mut attempts = Vec::new();
            if output.is_some() {
                generation = generation.with_trace(&mut attempts);
            }
            let result = build::expand_intent_file_with(&file, &mut generation);
            if let Some(mut output) = output {
                let trace = Trace {
                    templates: !no_templates,
                    use_llm: !no_llm,
                    success: result.is_ok(),
                    attempts,
                };
                output.write_all(toml::to_string(&trace)?.as_bytes())?;
            }
            print!("{}", result?.main_synapse);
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
