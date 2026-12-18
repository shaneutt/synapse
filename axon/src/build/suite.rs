//! Project cases belong to the runner and never enter the generation prompt.

use std::{collections::BTreeMap, error::Error, fs, io, path::Path};

use intent::{ast::IntentProgram, validator::pipeline_signature};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

// ---------------------------------------------------------------------------
// Project examples
// ---------------------------------------------------------------------------

/// Optional checks in the project root, read once by `axon test`.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Suite {
    /// Digest the file as read, without retaining a second copy of fixture data.
    #[serde(skip)]
    pub(super) sha256: Option<String>,
    /// Complete invocations of the application wrapper.
    pub(super) application: Vec<Application>,
    /// Executable properties for module functions.
    pub(super) filter: Vec<Filter>,
}

impl Suite {
    /// Fail malformed or inapplicable cases before generating a candidate.
    pub(super) fn load(dir: &Path, entry: &str, program: &IntentProgram) -> Result<Self, Box<dyn Error>> {
        let suite: Self = match fs::read_to_string(dir.join("examples.toml")) {
            Ok(text) => {
                let mut suite: Self =
                    toml::from_str(&text).map_err(|err| format!("invalid examples.toml: {}", err.message()))?;
                suite.sha256 = Some(crate::cache::hash_string(&text));
                suite
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(err) => return Err(format!("cannot read examples.toml: {err}").into()),
        };
        if program.applications.is_empty() {
            if !suite.application.is_empty() {
                return Err(format!("{entry}: examples.toml application cases require an application entry").into());
            }
            if suite.filter.is_empty() && !super::examples::has_cases(&program.modules) {
                return Err(format!("{entry}: no examples found on capabilities or pipelines").into());
            }
            for (index, filter) in suite.filter.iter().enumerate() {
                if !filter.valid_target(program)? {
                    return Err(format!(
                        "examples.toml: filter #{} requires a List<Int> -> List<Int> capability or pipeline named '{}'",
                        index + 1,
                        filter.function
                    )
                    .into());
                }
            }
        } else {
            if !suite.filter.is_empty() {
                return Err(format!("{entry}: examples.toml filter cases require a module entry").into());
            }
            if suite.application.is_empty() {
                return Err(format!("{entry}: no application examples found in examples.toml").into());
            }
            for (index, case) in suite.application.iter().enumerate() {
                if case.args.iter().any(|arg| arg.contains('\0'))
                    || case
                        .env
                        .iter()
                        .any(|(key, value)| key.is_empty() || key.contains(['\0', '=']) || value.contains('\0'))
                {
                    return Err(format!(
                        "examples.toml: application #{} has invalid arguments or environment",
                        index + 1
                    )
                    .into());
                }
            }
        }
        Ok(suite)
    }
}

/// One process invocation with byte-exact UTF-8 expectations.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Application {
    /// Arguments excluding the executable.
    #[serde(default)]
    pub(super) args: Vec<String>,
    /// Per-case environment bindings.
    #[serde(default)]
    pub(super) env: BTreeMap<String, String>,
    /// Expected exit code.
    pub(super) status: u8,
    /// Expected error output, including newlines.
    pub(super) stderr: String,
    /// Expected normal output, including newlines.
    pub(super) stdout: String,
}

/// A stable, complete selection of integers from a list.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    /// Name in the module entry's function namespace.
    pub(super) function: String,
    /// Membership criterion independent of the candidate implementation.
    pub(super) predicate: Predicate,
    /// Reproduces the generated input sequence on every platform.
    pub(super) seed: u64,
}

impl Filter {
    /// Always exercise empty input, mixed signs and non-adjacent duplicates.
    /// Hash a seed and length for reproducible samples concentrated near zero.
    pub(super) fn inputs(&self) -> impl Iterator<Item = Vec<i64>> {
        [vec![], vec![3, -2, 0, 3, -2, 7, -1]]
            .into_iter()
            .chain((1..=8_u8).map(|length| {
                Sha256::new()
                    .chain_update(self.seed.to_le_bytes())
                    .chain_update([length])
                    .finalize()
                    .iter()
                    .take(usize::from(length) * 2)
                    .map(|byte| i64::from(byte % 11) - 5)
                    .collect()
            }))
    }

    /// Resolve declared functions only. Generated implementation details are private.
    fn valid_target(&self, program: &IntentProgram) -> Result<bool, Box<dyn Error>> {
        for module in &program.modules {
            if let Some(cap) = module.capabilities.iter().find(|cap| cap.name == self.function) {
                return Ok(matches!(cap.inputs.as_slice(), [arg] if arg.ty == "List<Int>")
                    && cap.output.as_deref() == Some("List<Int>"));
            }
            if let Some(pipe) = module.pipelines.iter().find(|pipe| pipe.name == self.function) {
                let signature = pipeline_signature(pipe, &module.capabilities)?;
                return Ok(matches!(signature.inputs.as_slice(), [("List<Int>", _)]) && signature.output == "List<Int>");
            }
        }
        Ok(false)
    }
}

/// Only these two predicates can be emitted into the harness.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Predicate {
    /// Strictly negative integers.
    Negative,
    /// Strictly positive integers.
    Positive,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_repeat_random_inputs_and_keep_fixed_edges() -> Result<(), Box<dyn Error>> {
        let sample = |seed| -> Result<Vec<_>, toml::de::Error> {
            let filter: Filter = toml::from_str(&format!("function='keep'\npredicate='negative'\nseed={seed}"))?;
            Ok(filter.inputs().collect::<Vec<_>>())
        };
        let cases = sample(0)?;
        assert_eq!(cases, sample(0)?);
        assert_ne!(cases, sample(1)?);
        assert_eq!(cases.len(), 10);
        assert_eq!(cases.first(), Some(&Vec::new()));
        assert_eq!(cases.get(1), Some(&vec![3, -2, 0, 3, -2, 7, -1]));
        Ok(())
    }
}
