//! Offline bridge for the trusted fixtures in `benchmarks/`. The test modes
//! compile and run project code. Only use them with reviewed local inputs.

#![deny(unsafe_code)]

use std::{env, error::Error, fs, path::Path};

use axon::{
    build::{TestMode, test_with, to_app_meta},
    project::load_config,
};
use cortex::{compile_check, emitter, typed_ast::TypedProgram};
use intent::{
    lexer::lex,
    parser::parse,
    provider::{Fixture, Generation, Provider, ProviderError, Response},
};

/// Emit trusted Rust adapters or exercise a fresh or replayed Axon project.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mode = args.next().ok_or("expected a mode")?;
    let input = args.next().ok_or("expected a project or module path")?;
    let path = Path::new(&input);

    match mode.to_str() {
        Some("module") => print!("{}", emitter::emit_module(&compile_check(&fs::read_to_string(path)?)?)),
        Some("wrapper") => {
            let source = fs::read_to_string(path.join(&load_config(path)?.build.entry))?;
            print!("{}", wrapper(&source)?);
        },
        Some("replay") => {
            let mut offline = Generation::new(false, None);
            println!(
                "{}",
                test_with(path, &load_config(path)?, &mut offline, TestMode::Replay)?
            );
        },
        Some(route @ ("auto" | "model")) => {
            let replies = args.map(fs::read_to_string).collect::<Result<Vec<_>, _>>()?;
            let mut recording = Recording {
                calls: 0,
                fixture: Fixture::new(replies.iter().map(String::as_str)),
                path,
            };
            let mut generation = Generation::new(route == "auto", Some(&mut recording)).with_example_repair();
            let passed = test_with(path, &load_config(path)?, &mut generation, TestMode::Fresh)?;
            if generation.candidate.calls() != replies.len() {
                return Err("unexpected template selection or unused response".into());
            }
            println!("{passed}");
        },
        _ => return Err("expected module, wrapper, auto, model or replay".into()),
    }
    Ok(())
}

/// Use exactly the application driver that calls a generated Synapse entry.
/// Rust candidates supply `synapse_main` via an alias to their typed `run`.
fn wrapper(source: &str) -> Result<String, Box<dyn Error>> {
    let program = parse(&lex(source)?)?;
    let app = program.applications.first().ok_or("missing application")?;
    let empty = TypedProgram {
        declarations: vec![],
        imports: vec![],
    };
    Ok(emitter::emit_with_application(&empty, &to_app_meta(app)))
}

/// Allow the pilot to inspect what the compiler actually sent for each call.
struct Recording<'project> {
    /// Count prompt files independently of the candidate's call budget.
    calls: usize,
    /// No fallback transport is available.
    fixture: Fixture,
    /// A new temporary project for this candidate.
    path: &'project Path,
}

impl Provider for Recording<'_> {
    fn name(&self) -> &str {
        self.fixture.name()
    }

    fn generate(&mut self, prompt: &str) -> Result<Response, ProviderError> {
        self.calls += 1;
        fs::write(self.path.join(format!("prompt-{}.txt", self.calls)), prompt)
            .map_err(|error| ProviderError::Failed(error.to_string()))?;
        self.fixture.generate(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_leaves_only_the_entry_for_the_candidate() -> Result<(), Box<dyn Error>> {
        let rust = wrapper("application demo:\n  args:\n    flag: --loud\n  intent: print the greeting\n")?;
        assert!(rust.contains("fn main()"));
        assert!(rust.contains("let result = synapse_main(loud);"));
        assert!(!rust.contains("fn synapse_main("));
        assert!(rust.contains("unknown flag: "));
        Ok(())
    }
}
