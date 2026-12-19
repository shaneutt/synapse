use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use intent::{
    llm::ExpandedApplication,
    provider::{Candidate, Generation},
};
use sha2::{Digest, Sha256};

use crate::project::ProjectConfig;

/// Distinguishes simultaneous writes within this process.
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);

/// Cache directory name, created next to `synapse.toml`.
const CACHE_DIR: &str = ".synapse-cache";

/// Manifest filename inside the cache directory.
const MANIFEST_FILE: &str = "manifest.toml";

/// Subdirectory for cached intent expansions.
const EXPANDED_DIR: &str = "expanded";

/// Last successful suite for each entry, reserved for explicit replay.
const PASSED_DIR: &str = "passed";

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// Persistent build manifest tracking source hashes and outputs.
///
/// Stored as TOML in `.synapse-cache/manifest.toml`.
///
/// ```
/// # use axon::cache::CacheManifest;
/// let m = CacheManifest::default();
/// assert!(m.files.is_empty());
/// ```
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CacheManifest {
    /// Active entry of this successful build, including its directory.
    #[serde(default)]
    pub entry: String,
    /// Project identity, also used to generate Cargo packages.
    #[serde(default)]
    pub project: String,
    /// Compiler releases used for this snapshot.
    #[serde(default)]
    pub compiler: String,
    /// Whether template matching was allowed.
    #[serde(default)]
    pub templates: bool,
    /// Enabled model provider, if any.
    pub provider: Option<String>,
    /// Requested model identifier, if pinned.
    pub model: Option<String>,
    /// Project version recorded at the start of compilation.
    #[serde(default)]
    pub version: String,
    /// Whether the intent compiler was allowed to use a model.
    #[serde(default)]
    pub use_llm: bool,
    /// Expansion rules used for both cached source and its compiled binary.
    #[serde(default)]
    pub intent_revision: u32,
    /// Prompt format used when model generation was enabled.
    #[serde(default)]
    pub prompt_version: u32,
    /// Cargo owns freshness of its dependency graph.
    #[serde(default)]
    pub uses_cargo: bool,
    /// Compiler settings for the recorded executable.
    #[serde(default)]
    pub rustc_args: Vec<String>,
    /// Higher priority import candidates absent at resolution time.
    #[serde(default)]
    pub absent: Vec<PathBuf>,

    /// SHA-256 hex digest of each source file, keyed by relative path.
    #[serde(default)]
    pub files: BTreeMap<String, String>,

    /// SHA-256 hex digest of each `.intent` source file.
    #[serde(default)]
    pub intent: BTreeMap<String, String>,

    /// SHA-256 hex digest of the emitted Rust source.
    #[serde(default)]
    pub output: OutputHashes,
}

/// Compiler releases are independent of project, template and prompt versions.
fn compiler_version() -> String {
    format!(
        "axon {} cortex {} intent {}",
        env!("CARGO_PKG_VERSION"),
        cortex::VERSION,
        intent::VERSION
    )
}

impl CacheManifest {
    /// Start a new build record with the exact entry bytes being compiled.
    pub(crate) fn new(config: &ProjectConfig, source: &str, generation: &Generation<'_>) -> Self {
        let use_llm = generation.provider.is_some();
        let mut record = Self {
            entry: config.build.entry.clone(),
            version: config.project.version.clone(),
            project: config.project.name.clone(),
            compiler: compiler_version(),
            templates: generation.templates,
            provider: generation.provider.as_ref().map(|provider| provider.name().to_owned()),
            model: generation
                .provider
                .as_ref()
                .and_then(|provider| provider.model().map(str::to_owned)),
            use_llm,
            rustc_args: cortex::NATIVE_RUSTC_ARGS.iter().copied().map(String::from).collect(),
            ..Self::default()
        };
        let inputs = if record.entry.ends_with(".intent") {
            record.intent_revision = intent::templates::VERSION;
            if use_llm {
                record.prompt_version = intent::prompt::VERSION;
            }
            &mut record.intent
        } else {
            &mut record.files
        };
        inputs.insert(record.entry.clone(), hash_string(source));
        record
    }
}

/// Hashes for the compiler output artifacts.
///
/// ```
/// # use axon::cache::OutputHashes;
/// let o = OutputHashes::default();
/// assert!(o.rust.is_empty());
/// ```
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OutputHashes {
    /// SHA-256 of the checked expansion used for this compilation.
    #[serde(default)]
    pub expansion: String,

    /// SHA-256 of the emitted `.rs` file.
    #[serde(default)]
    pub rust: String,

    /// SHA-256 of the compiled binary.
    #[serde(default)]
    pub binary: String,

    /// Path to the compiled binary.
    #[serde(default)]
    pub binary_path: String,
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

/// Computes the SHA-256 hex digest of a file's contents.
///
/// # Errors
///
/// Returns an error if the file cannot be read.
///
/// ```no_run
/// # use axon::cache::hash_file;
/// let digest = hash_file(std::path::Path::new("Cargo.toml")).unwrap();
/// assert_eq!(digest.len(), 64);
/// ```
pub fn hash_file(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(hex_sha256(&bytes))
}

/// Computes the SHA-256 hex digest of a string.
///
/// ```
/// # use axon::cache::hash_string;
/// let d = hash_string("hello");
/// assert_eq!(d.len(), 64);
/// ```
pub fn hash_string(content: &str) -> String {
    hex_sha256(content.as_bytes())
}

/// Raw SHA-256 to lowercase hex.
fn hex_sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().fold(String::with_capacity(64), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

// ---------------------------------------------------------------------------
// Manifest I/O
// ---------------------------------------------------------------------------

/// Returns the cache directory path for a project.
fn cache_dir(project_dir: &Path) -> PathBuf {
    project_dir.join(CACHE_DIR)
}

/// Returns the manifest file path for a project.
fn manifest_path(project_dir: &Path) -> PathBuf {
    cache_dir(project_dir).join(MANIFEST_FILE)
}

/// Loads the cache manifest, returning `None` if it does not exist.
///
/// ```no_run
/// # use axon::cache::load_manifest;
/// let m = load_manifest(std::path::Path::new("."));
/// ```
pub fn load_manifest(dir: &Path) -> Option<CacheManifest> {
    let path = manifest_path(dir);
    let text = fs::read_to_string(&path).ok()?;
    toml::from_str(&text).ok()
}

/// Writes the cache manifest to disk, creating the cache directory if
/// needed.
///
/// # Errors
///
/// Returns an error if the directory or file cannot be written.
///
/// ```no_run
/// # use axon::cache::{save_manifest, CacheManifest};
/// save_manifest(std::path::Path::new("."), &CacheManifest::default()).unwrap();
/// ```
pub fn save_manifest(dir: &Path, manifest: &CacheManifest) -> Result<(), Box<dyn std::error::Error>> {
    let cd = cache_dir(dir);
    fs::create_dir_all(&cd)?;
    let text = toml::to_string_pretty(manifest)?;
    write_record(&manifest_path(dir), &text)
}

/// Keep readers on the previous complete record until the replacement is ready.
fn write_record(path: &Path, text: &str) -> Result<(), Box<dyn std::error::Error>> {
    let id = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), id));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(text.as_bytes());
    drop(file);
    if let Err(error) = result.and_then(|()| fs::rename(&tmp, path)) {
        drop(fs::remove_file(tmp));
        return Err(error.into());
    }
    Ok(())
}

/// Removes the entire cache directory.
///
/// # Errors
///
/// Returns an error if the directory cannot be removed.
pub fn clear_cache(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let cd = cache_dir(dir);
    if cd.exists() {
        fs::remove_dir_all(&cd)?;
        tracing::info!(path = %cd.display(), "cleared cache");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Up-to-date check
// ---------------------------------------------------------------------------

/// Checks the last successful build against its project, inputs and executable.
/// Projects using Cargo defer dependency checks to Cargo.
///
/// ```
/// # use axon::{cache::is_up_to_date, project::{load_config, scaffold}};
/// # let dir = tempfile::tempdir()?;
/// let project = dir.path().join("demo");
/// scaffold(&project)?;
/// let config = load_config(&project)?;
/// assert!(!is_up_to_date(&project, &config));
/// axon::build::build(&project, &config, false, false)?;
/// assert!(is_up_to_date(&project, &config));
/// std::fs::write(project.join("src/main.synapse"), "bad input")?;
/// assert!(!is_up_to_date(&project, &config));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn is_up_to_date(dir: &Path, config: &ProjectConfig) -> bool {
    matches_build(dir, config, None)
}

/// Check expansion policy too when the caller requests a particular build mode.
pub(crate) fn matches_build(dir: &Path, config: &ProjectConfig, mode: Option<bool>) -> bool {
    let Some(record) = load_manifest(dir) else {
        return false;
    };
    let output = crate::build::binary_path(dir, &config.project.name);
    let is_intent = record.entry.ends_with(".intent");
    let entry_hashes = if is_intent { &record.intent } else { &record.files };
    !record.uses_cargo
        && record.rustc_args == cortex::NATIVE_RUSTC_ARGS
        && record.entry == config.build.entry
        && record.version == config.project.version
        && record.project == config.project.name
        && (!is_intent
            || (record.templates
                && record.model.is_none()
                && record.provider.as_deref() == record.use_llm.then_some("claude")))
        && record.compiler == compiler_version()
        && (!is_intent
            || hash_file(&expanded_path(dir, &record.entry, EXPANDED_DIR))
                .is_ok_and(|actual| actual == record.output.expansion))
        && (!is_intent || record.intent_revision == intent::templates::VERSION)
        && (!is_intent || !record.use_llm || record.prompt_version == intent::prompt::VERSION)
        && (!is_intent || mode.is_none_or(|use_llm| use_llm == record.use_llm))
        && entry_hashes.contains_key(&record.entry)
        && output == Path::new(&record.output.binary_path)
        && record.absent.iter().all(|path| !dir.join(path).is_file())
        && record
            .files
            .iter()
            .chain(&record.intent)
            .all(|(path, digest)| hash_file(&dir.join(path)).is_ok_and(|actual| actual == *digest))
        && hash_file(&output).is_ok_and(|digest| digest == record.output.binary)
}

// ---------------------------------------------------------------------------
// Intent expansion cache
// ---------------------------------------------------------------------------

/// Invalidate automatic hits while retaining successful suites for replay.
pub(crate) fn forget_build(dir: &Path) -> std::io::Result<()> {
    if let Err(error) = fs::remove_dir_all(cache_dir(dir).join(EXPANDED_DIR)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error);
        }
    }
    remove_record(&manifest_path(dir))
}

/// A failed fresh generation must not fall back to an older automatic hit.
pub(crate) fn forget_expansion(dir: &Path, entry: &str) -> std::io::Result<()> {
    remove_record(&expanded_path(dir, entry, EXPANDED_DIR))
}

/// Missing records are already invalidated.
fn remove_record(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// A passing suite is evidence for the exact snapshot stored alongside it.
/// The entry hash covers inline examples. Never store fixture environment values.
#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct Passed {
    /// Number of invocations that completed successfully.
    pub(crate) count: usize,
    /// Digest of the project cases, including seeds and environment overrides.
    pub(crate) examples_toml: Option<String>,
    /// Resolved Cargo graph for the offline test executable, when present.
    pub(crate) cargo_lock: Option<String>,
}

/// Main source, generated dependencies and any test evidence commit atomically.
#[derive(serde::Deserialize, serde::Serialize)]
struct Expansion<S, M, I, C> {
    /// Calls already made for this checked expansion, if generated by Axon.
    candidate: Option<C>,
    /// Project snapshot or source digest for standalone calls.
    inputs: I,
    /// Expanded entry point.
    main: S,
    /// Generated Synapse sources keyed by module name.
    modules: M,
    /// Present only after a complete successful suite.
    passed: Option<Passed>,
}

/// Full entry paths disambiguate equal filenames in different directories.
fn expanded_path(dir: &Path, entry: &str, category: &str) -> PathBuf {
    cache_dir(dir)
        .join(category)
        .join(format!("{}.toml", hash_string(entry)))
}

/// On disk the entry and every generated file are owned by the same record.
type SavedExpansion<I> = Expansion<String, HashMap<String, String>, I, Candidate>;

/// Verify the entire original payload before interpreting any fields.
fn load_expansion<I: serde::de::DeserializeOwned>(path: &Path) -> Option<(SavedExpansion<I>, String)> {
    let text = fs::read_to_string(path).ok()?;
    let (header, payload) = text.split_once('\n')?;
    if header.strip_prefix("# sha256 ")? != hash_string(payload) {
        return None;
    }
    Some((toml::from_str(payload).ok()?, hash_string(&text)))
}

/// Keep a passing record separate so a failed regeneration can never overwrite it.
fn save_record(
    dir: &Path,
    entry: &str,
    inputs: impl serde::Serialize,
    candidate: Option<&Candidate>,
    main: &str,
    modules: &HashMap<String, String>,
    passed: Option<Passed>,
) -> Result<String, Box<dyn std::error::Error>> {
    let category = if passed.is_some() { PASSED_DIR } else { EXPANDED_DIR };
    let modules = modules.iter().collect::<BTreeMap<_, _>>();
    let payload = toml::to_string(&Expansion {
        candidate,
        inputs,
        main,
        modules,
        passed,
    })?;
    let text = format!("# sha256 {}\n{payload}", hash_string(&payload));
    fs::create_dir_all(cache_dir(dir).join(category))?;
    write_record(&expanded_path(dir, entry, category), &text)?;
    Ok(hash_string(&text))
}

/// Automatic reuse requires identical inputs. Replay selects historical code
/// for this entry only and never lends the old result to the current suite.
pub(crate) fn cached_application(
    dir: &Path,
    current: &CacheManifest,
    replay: bool,
) -> Option<(ExpandedApplication, String, Candidate)> {
    let category = if replay { PASSED_DIR } else { EXPANDED_DIR };
    let path = expanded_path(dir, &current.entry, category);
    let (cached, hash) = load_expansion::<CacheManifest>(&path)?;
    if cached.inputs.entry != current.entry
        || cached.passed.is_some() != replay
        || (!replay && cached.inputs != *current)
    {
        return None;
    }
    Some((
        ExpandedApplication {
            main_synapse: cached.main,
            modules: cached.modules,
        },
        hash,
        cached.candidate.unwrap_or_default(),
    ))
}

/// Save the snapshot in memory, never a later read of mutable files or cache entries.
pub(crate) fn store_application(
    dir: &Path,
    inputs: &CacheManifest,
    candidate: &Candidate,
    main: &str,
    modules: &HashMap<String, String>,
    passed: Option<Passed>,
) -> Result<String, Box<dyn std::error::Error>> {
    save_record(dir, &inputs.entry, inputs, Some(candidate), main, modules, passed)
}

/// Returns a standalone expansion saved for the supplied source hash.
pub fn load_cached_expansion(dir: &Path, intent_entry: &str, current_hash: &str) -> Option<String> {
    let (cached, _) = load_expansion::<String>(&expanded_path(dir, intent_entry, EXPANDED_DIR))?;
    (cached.inputs == current_hash).then_some(cached.main)
}

/// Stores a standalone expansion for the current entry file.
///
/// # Errors
///
/// Returns an error if the input cannot be read or the cache cannot be written.
///
/// ```
/// # use axon::cache::{hash_string, load_cached_expansion, save_expansion};
/// # let dir = tempfile::tempdir()?;
/// for (name, text) in [("a/main.intent", "one"), ("b/main.intent", "two")] {
///     let path = dir.path().join(name);
///     std::fs::create_dir_all(path.parent().unwrap())?;
///     std::fs::write(path, text)?;
///     save_expansion(dir.path(), name, text)?;
/// }
/// assert_eq!(
///     load_cached_expansion(dir.path(), "a/main.intent", &hash_string("one")).as_deref(),
///     Some("one")
/// );
/// assert!(load_cached_expansion(dir.path(), "a/main.intent", &hash_string("two")).is_none());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn save_expansion(dir: &Path, intent_entry: &str, synapse_source: &str) -> Result<(), Box<dyn std::error::Error>> {
    let digest = hash_file(&dir.join(intent_entry))?;
    save_record(dir, intent_entry, digest, None, synapse_source, &HashMap::new(), None)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::fs;

    use intent::provider::Claude;

    use super::*;

    #[test]
    fn hash_string_deterministic() {
        let a = hash_string("hello world");
        let b = hash_string("hello world");
        assert_eq!(a, b, "same input must produce same hash");
        assert_eq!(a.len(), 64, "SHA-256 hex digest must be 64 chars");
    }

    #[test]
    fn hash_string_differs_for_different_input() {
        let a = hash_string("alpha");
        let b = hash_string("bravo");
        assert_ne!(a, b, "different inputs must produce different hashes");
    }

    #[test]
    fn hash_string_known_value() {
        let digest = hash_string("hello");
        assert_eq!(
            digest, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
            "must match the well-known SHA-256 of 'hello'"
        );
    }

    #[test]
    fn hash_file_matches_hash_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        fs::write(&path, "test content").unwrap();
        let file_hash = hash_file(&path).unwrap();
        let str_hash = hash_string("test content");
        assert_eq!(file_hash, str_hash, "hash_file and hash_string must agree");
    }

    #[test]
    fn manifest_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut manifest = CacheManifest::default();
        manifest
            .files
            .insert("src/main.synapse".to_owned(), "abc123".to_owned());
        manifest
            .intent
            .insert("src/main.intent".to_owned(), "def456".to_owned());
        manifest.output.rust = "rusthash".to_owned();
        manifest.output.binary = "binhash".to_owned();
        manifest.output.binary_path = "target/demo".to_owned();

        save_manifest(dir.path(), &manifest).unwrap();
        let loaded = load_manifest(dir.path()).expect("manifest should load");

        assert_eq!(
            loaded.files.get("src/main.synapse").unwrap(),
            "abc123",
            "file hash roundtrip"
        );
        assert_eq!(
            loaded.intent.get("src/main.intent").unwrap(),
            "def456",
            "intent hash roundtrip"
        );
        assert_eq!(loaded.output.rust, "rusthash", "output rust hash roundtrip");
        assert_eq!(loaded.output.binary, "binhash", "output binary hash roundtrip");
        assert_eq!(loaded.output.binary_path, "target/demo", "binary path roundtrip");
    }

    #[test]
    fn load_manifest_missing_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_manifest(dir.path()).is_none(), "missing manifest must return None");
    }

    #[test]
    fn clear_cache_removes_directory() {
        let dir = tempfile::tempdir().unwrap();
        let cd = dir.path().join(CACHE_DIR);
        fs::create_dir_all(&cd).unwrap();
        fs::write(cd.join("junk.txt"), "data").unwrap();
        clear_cache(dir.path()).unwrap();
        assert!(!cd.exists(), "cache directory must be removed");
    }

    #[test]
    fn clear_cache_noop_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        clear_cache(dir.path()).unwrap();
    }

    #[test]
    fn is_up_to_date_false_without_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let config: ProjectConfig = toml::from_str(
            r#"
            [project]
            name = "test"
            version = "0.1.0"
            [build]
            entry = "src/main.synapse"
            "#,
        )
        .unwrap();
        assert!(!is_up_to_date(dir.path(), &config), "must be stale without manifest");
    }

    #[test]
    fn freshness_requires_the_exact_project_inputs_and_binary() {
        for entry in ["src/main.intent", "src/main.synapse"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("demo");
            crate::project::scaffold(&root).unwrap();
            let mut config = crate::project::load_config(&root).unwrap();
            config.build.entry = entry.to_owned();
            fs::write(root.join(entry), "source").unwrap();
            let binary = crate::build::binary_path(&root, "demo");
            fs::create_dir_all(binary.parent().unwrap()).unwrap();
            let mut manifest =
                CacheManifest::new(&config, "source", &Generation::new(true, Some(&mut Claude::default())));
            manifest.output.expansion =
                store_application(&root, &manifest, &Candidate::default(), "source", &HashMap::new(), None).unwrap();
            manifest.output.binary_path = binary.display().to_string();
            manifest.output.binary = hash_string("binary");
            manifest.files.insert("lib.synapse".into(), hash_string("library"));
            manifest.absent.push("other.synapse".into());
            save_manifest(&root, &manifest).unwrap();
            fs::write(root.join("lib.synapse"), "library").unwrap();
            assert!(!is_up_to_date(&root, &config));
            fs::write(&binary, "binary").unwrap();
            assert!(is_up_to_date(&root, &config));
            assert_eq!(matches_build(&root, &config, Some(false)), entry.ends_with(".synapse"));
            manifest.rustc_args.clear();
            save_manifest(&root, &manifest).unwrap();
            assert!(!is_up_to_date(&root, &config));
            manifest.rustc_args = cortex::NATIVE_RUSTC_ARGS.iter().copied().map(String::from).collect();
            save_manifest(&root, &manifest).unwrap();
            fs::write(root.join("other.synapse"), "new").unwrap();
            assert!(!is_up_to_date(&root, &config));
            fs::remove_file(root.join("other.synapse")).unwrap();
            fs::write(root.join(entry), "edited").unwrap();
            assert!(!is_up_to_date(&root, &config));
            fs::write(root.join(entry), "source").unwrap();
            config.project.name = "changed".into();
            assert!(!is_up_to_date(&root, &config));
            config.project.name = "demo".into();
            assert!(is_up_to_date(&root, &config));
            fs::write(&binary, "different").unwrap();
            assert!(!is_up_to_date(&root, &config));
            fs::write(&binary, "binary").unwrap();
            fs::remove_file(root.join("lib.synapse")).unwrap();
            assert!(!is_up_to_date(&root, &config));
        }
    }

    #[test]
    fn old_template_rules_cannot_supply_a_binary_or_expansion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("demo");
        crate::project::scaffold(&root).unwrap();
        let mut config = crate::project::load_config(&root).unwrap();
        config.build.entry = "src/main.intent".into();
        let entry = &config.build.entry;
        let source =
            "module math:\n  capability main:\n    input: Int n\n    output: Int\n    intent: factorial plus one";
        fs::write(root.join(entry), source).unwrap();
        let mut old = CacheManifest::new(&config, source, &Generation::new(true, None));
        old.intent_revision = 0;
        let expanded = ExpandedApplication {
            main_synapse: "function main(Int n) -> Int\n  returns 1".into(),
            modules: HashMap::new(),
        };
        old.output.expansion = store_application(
            &root,
            &old,
            &Candidate::default(),
            &expanded.main_synapse,
            &expanded.modules,
            None,
        )
        .unwrap();
        let binary = crate::build::binary_path(&root, "demo");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(&binary, "old binary").unwrap();
        old.output.binary_path = binary.display().to_string();
        old.output.binary = hash_file(&binary).unwrap();
        save_manifest(&root, &old).unwrap();

        assert!(!is_up_to_date(&root, &config));
        let err = crate::build::build(&root, &config, false, false).unwrap_err();
        assert!(err.to_string().contains("no template matches intent"), "{err}");

        old.intent_revision = intent::templates::VERSION;
        old.use_llm = true;
        old.provider = Some("claude".into());
        save_manifest(&root, &old).unwrap();
        assert!(!is_up_to_date(&root, &config), "build predates prompt versioning");
        old.prompt_version = intent::prompt::VERSION;
        save_manifest(&root, &old).unwrap();
        assert!(is_up_to_date(&root, &config));
    }

    #[test]
    fn expansions_are_isolated_complete_and_independent_of_binary_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let app = ExpandedApplication {
            main_synapse: "import lib".into(),
            modules: [("lib".to_owned(), "source".to_owned())].into(),
        };
        let root = dir.path();
        let mut inputs = CacheManifest {
            entry: "a/main.intent".into(),
            ..CacheManifest::default()
        };
        let hash = store_application(
            root,
            &inputs,
            &Candidate::default(),
            &app.main_synapse,
            &app.modules,
            None,
        )
        .unwrap();
        let path = expanded_path(root, &inputs.entry, EXPANDED_DIR);
        assert_eq!(hash, hash_file(&path).unwrap());
        assert!(load_manifest(root).is_none());
        assert_eq!(cached_application(root, &inputs, false).unwrap().0, app);
        assert!(cached_application(root, &inputs, true).is_none());
        inputs.entry = "b/main.intent".into();
        assert!(cached_application(root, &inputs, false).is_none());
        inputs.entry = "a/main.intent".into();
        inputs.compiler = "different".into();
        assert!(cached_application(root, &inputs, false).is_none());
        inputs.compiler.clear();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("source", "changed")).unwrap();
        assert!(cached_application(root, &inputs, false).is_none());
        fs::write(path, "incomplete").unwrap();
        assert!(cached_application(root, &inputs, false).is_none());
    }
}
