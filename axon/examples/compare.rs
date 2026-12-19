//! Offline bridge for one fresh benchmark expansion. Only exchange plain
//! source and an attempt trace. The host owns transport, execution and scoring.

#![deny(unsafe_code)]

use std::{env, error::Error, fs, path::Path};

use axon::build::{expand_intent_file_with, to_app_meta};
use cortex::{
    compile_check, compile_check_with_modules, emitter,
    module::{ModuleMap, discover_modules, extract_api},
};
use intent::{
    lexer::lex,
    parser::parse,
    provider::{Attempt, Fixture, Generation, Provider, ProviderError, Response},
};

/// Never spawn a provider. Export only the first prompt needing a new reply.
struct Offline(Fixture);

impl Provider for Offline {
    fn name(&self) -> &'static str {
        "offline"
    }

    fn generate(&mut self, prompt: &str) -> Result<Response, ProviderError> {
        let result = self.0.generate(prompt);
        if result.is_err() {
            fs::write("request", prompt).map_err(|e| ProviderError::Failed(e.to_string()))?;
        }
        result
    }
}

/// Attempts include failures and requests for another response.
#[derive(Default, serde::Serialize)]
struct Trace {
    /// In the order observed by the expander.
    attempts: Vec<Attempt>,
}

/// Reconstruct this attempt from the responses received so far. The expansion
/// never reads a cache and the fixture has no fallback to a live provider.
fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let templates = match args.next().as_deref().and_then(|mode| mode.to_str()) {
        Some("auto") => true,
        Some("model") => false,
        _ => return Err("expected auto or model".into()),
    };
    let replies = args.map(fs::read_to_string).collect::<Result<Vec<_>, _>>()?;
    let mut provider = Offline(Fixture::new(replies.iter().map(String::as_str)));
    let mut trace = Trace::default();
    let mut generation = Generation::new(templates, Some(&mut provider)).with_trace(&mut trace.attempts);
    let path = Path::new("src/main.intent");
    let result = expand_intent_file_with(path, &mut generation);
    fs::write("trace.toml", toml::to_string(&trace)?)?;
    let expanded = result?;
    emit(path, &expanded.main_synapse)?;
    Ok(())
}

/// Emit the actual application driver or a list program without a driver.
/// Standalone local modules are the only dependencies in the frozen tasks.
fn emit(path: &Path, source: &str) -> Result<(), Box<dyn Error>> {
    let mut apis = ModuleMap::new();
    for (name, file) in discover_modules(Path::new("src")) {
        let module = compile_check(&fs::read_to_string(file)?)?;
        apis.insert(name.clone(), extract_api(&name, &module));
    }
    let typed = compile_check_with_modules(source, &apis)?;
    let program = parse(&lex(&fs::read_to_string(path)?)?)?;
    let rust = match program.applications.first() {
        Some(app) => emitter::emit_with_application(&typed, &to_app_meta(app)),
        None => emitter::emit_without_main(&typed),
    };
    print!("{rust}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_returned_verbatim() -> Result<(), ProviderError> {
        let mut provider = Offline(Fixture::new(["first\n", "second"]));
        assert_eq!(provider.generate("prompt")?.bytes, b"first\n");
        assert_eq!(provider.generate("repair")?.bytes, b"second");
        Ok(())
    }
}
