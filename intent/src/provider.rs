use std::{
    collections::{BTreeMap, VecDeque},
    process::Command,
    time::Instant,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::error::IntentError;

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

/// Supplies one raw response per invocation. Intent constructs the prompt,
/// checks the response and decides whether to retry. Identifiers appear in
/// evaluation records, so use public names without credentials or paths.
pub trait Provider {
    /// Stable provider identifier.
    fn name(&self) -> &str;

    /// Model identifier when known. An unpinned default may be unknown.
    fn model(&self) -> Option<&str> {
        None
    }

    /// Submit exactly one prompt, leaving fences and invalid bytes intact.
    ///
    /// # Errors
    ///
    /// Returns a [`ProviderError`] on transport failure. Only received
    /// responses are eligible for retry.
    fn generate(&mut self, prompt: &str) -> Result<Response, ProviderError>;
}

/// Provider failures are distinct from compiler diagnostics.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    /// The provider reported a failure while processing this prompt.
    #[error("{0}")]
    Failed(String),
    /// The provider could not be reached or started.
    #[error("{0}")]
    Unavailable(String),
}

impl From<ProviderError> for IntentError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::Failed(message) => Self::LlmFailed { message },
            ProviderError::Unavailable(message) => Self::LlmUnavailable { message },
        }
    }
}

/// Unchecked bytes and any measurements supplied by the provider.
pub struct Response {
    /// Complete provider output before decoding or removing Markdown fences.
    pub bytes: Vec<u8>,
    /// Reported measurements. Missing data stays unknown.
    pub usage: Usage,
}

impl From<&str> for Response {
    fn from(text: &str) -> Self {
        Self {
            bytes: text.into(),
            usage: Usage::default(),
        }
    }
}

/// Per-call usage. A measured zero is distinct from an unavailable measurement.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Usage {
    /// Cost in millionths of one US dollar.
    pub cost_microusd: Option<u64>,
    /// Tokens in the input.
    pub input_tokens: Option<u64>,
    /// Tokens in the response.
    pub output_tokens: Option<u64>,
}

/// The default provider uses the local `claude` CLI in text mode.
#[derive(Default)]
pub struct Claude {
    /// Optional identifier passed to the CLI's `--model` flag.
    pub model: Option<String>,
}

impl Provider for Claude {
    fn name(&self) -> &str {
        "claude"
    }

    fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn generate(&mut self, prompt: &str) -> Result<Response, ProviderError> {
        let mut command = Command::new("claude");
        command.args(["-p", prompt, "--output-format", "text"]);
        if let Some(model) = &self.model {
            command.arg("--model").arg(model);
        }
        let output = command.output().map_err(|error| {
            ProviderError::Unavailable(format!("failed to run 'claude': {error}. Is Claude Code installed?"))
        })?;
        if !output.status.success() {
            return Err(ProviderError::Failed(format!("claude exited with {}", output.status)));
        }
        Ok(Response {
            bytes: output.stdout,
            usage: Usage::default(),
        })
    }
}

/// Offline provider that returns a fixed sequence of responses, including retries.
///
/// ```
/// # use intent::provider::{Fixture, Provider};
/// let mut fixture = Fixture::new(["first", "second"]);
/// assert_eq!(fixture.generate("a")?.bytes, b"first");
/// assert_eq!(fixture.generate("b")?.bytes, b"second");
/// assert!(fixture.generate("c").is_err());
/// # Ok::<(), intent::error::IntentError>(())
/// ```
pub struct Fixture(VecDeque<Response>);

impl Fixture {
    /// Supply responses in invocation order.
    pub fn new<Responses, Item>(responses: Responses) -> Self
    where
        Responses: IntoIterator<Item = Item>,
        Item: Into<Response>,
    {
        Self(responses.into_iter().map(Into::into).collect())
    }
}

impl Provider for Fixture {
    fn name(&self) -> &str {
        "fixture"
    }

    fn generate(&mut self, _prompt: &str) -> Result<Response, ProviderError> {
        self.0
            .pop_front()
            .ok_or_else(|| ProviderError::Failed("fixture has no remaining responses".to_owned()))
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Why a declaration needed the program's one extra call.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Repair {
    /// Invalid generated source or a declaration mismatch.
    Compiler,
    /// A failed inline example.
    Example,
}

/// Generation history for one candidate, including any cached calls.
/// Store it only with its matching checked expansion. It can contain
/// generated source for capabilities that are still eligible for repair.
#[derive(Default, Deserialize, Serialize)]
pub struct Candidate {
    /// Actual calls across all declarations, including transport failures.
    pub(crate) calls: usize,
    /// Preserve each generated fragment's imports and private helpers.
    pub(crate) fragments: BTreeMap<String, String>,
    /// A spent allowance stays spent when this candidate is reused.
    pub(crate) repair: Option<Repair>,
}

impl Candidate {
    /// Total provider calls for this candidate. Traces only include new calls.
    pub fn calls(&self) -> usize {
        self.calls
    }
}

/// Routing and optional recording shared across one expansion. Set
/// `provider` to `None` to prevent all model calls.
#[non_exhaustive]
pub struct Generation<'run> {
    /// Current program's history. A fresh expansion starts a new candidate.
    pub candidate: Candidate,
    /// Source of model responses.
    pub provider: Option<&'run mut dyn Provider>,
    /// Allow a failing inline example to spend any remaining repair allowance.
    pub repair_examples: bool,
    /// Whether compatible capabilities can use templates.
    pub templates: bool,
    /// Ordered record of selected templates and provider calls.
    pub trace: Option<&'run mut Vec<Attempt>>,
}

impl<'run> Generation<'run> {
    /// Choose templates and generation independently.
    pub fn new(templates: bool, provider: Option<&'run mut dyn Provider>) -> Self {
        Self {
            candidate: Candidate::default(),
            provider,
            repair_examples: false,
            templates,
            trace: None,
        }
    }

    /// Allow repair from visible examples when testing a generated module.
    /// Static expansion still only repairs invalid provider responses.
    ///
    /// ```
    /// # use intent::provider::{Fixture, Generation};
    /// let mut fixture = Fixture::new(["answer"]);
    /// let generation = Generation::new(false, Some(&mut fixture)).with_example_repair();
    /// assert!(generation.repair_examples);
    /// assert_eq!(generation.candidate.calls(), 0);
    /// ```
    #[must_use]
    pub fn with_example_repair(mut self) -> Self {
        self.repair_examples = true;
        self
    }

    /// Append attempts to the caller's trace, including failed calls.
    #[must_use]
    pub fn with_trace(mut self, trace: &'run mut Vec<Attempt>) -> Self {
        self.trace = Some(trace);
        self
    }
}

/// One template selection or provider invocation, in execution order.
/// Digests are lowercase SHA-256 hex. No prompts, responses or diagnostics
/// are included.
#[derive(Debug, Serialize)]
pub struct Attempt {
    /// Intent declaration name.
    pub name: String,
    /// One-based attempt for this declaration.
    pub attempt: u32,
    /// Time spent selecting and rendering a template or calling the provider.
    pub elapsed_us: u64,
    /// Digest of the template request or exact prompt bytes.
    pub input_sha256: String,
    /// Result for this fragment before composition into the final program.
    pub outcome: Outcome,
    /// Digest of the emitted template or raw response. Absent on transport errors.
    pub output_sha256: Option<String>,
    /// Feedback used for a repair call. Absent on initial generation.
    pub repair: Option<Repair>,
    /// Selected implementation.
    #[serde(flatten)]
    pub route: Route,
    /// Kind of declaration being generated.
    pub target: Target,
}

/// Distinguishes declarations that can share a name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Entry point of an application.
    Application,
    /// A capability in an Intent module.
    Capability,
    /// A generated dependency of an application.
    Module,
}

/// The code generator responsible for an attempt.
#[derive(Debug, Serialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum Route {
    /// A model invocation.
    Provider {
        /// Model identifier if available.
        model: Option<String>,
        /// Version of the shared prompt format.
        prompt_version: u32,
        /// Provider identifier.
        provider: String,
        /// Measurements available for this response.
        #[serde(flatten)]
        usage: Usage,
    },
    /// A deterministic template.
    Template {
        /// Selected operation independent of the user's function name.
        template: &'static str,
        /// Version of the template rules and emitters.
        template_version: u32,
    },
}

/// Result of generating a single fragment.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// A template emitted code or the provider response passed its checks.
    Accepted,
    /// The provider call failed.
    Failed,
    /// The response failed decoding, compilation or declaration checks.
    Invalid,
}

/// Hash only the bytes that describe a request or response.
pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Record microseconds with an integer representation supported by TOML.
pub(crate) fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_preserves_invalid_bytes_and_never_repeats_an_exhausted_response() {
        let usage = Usage {
            input_tokens: Some(0),
            ..Usage::default()
        };
        let mut fixture = Fixture::new([Response {
            bytes: vec![255],
            usage,
        }]);
        let response = fixture.generate("first").unwrap();
        assert_eq!(response.bytes, [255]);
        assert_eq!(response.usage, usage);
        assert!(matches!(fixture.generate("second"), Err(ProviderError::Failed(_))));
    }
}
