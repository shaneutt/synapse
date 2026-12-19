use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use cortex::{
    emitter::{AppEnvVar, AppFlag, AppMeta, AppPositional, CrateSpec},
    typed_ast::TypedProgram,
};
use intent::{
    ast::{Application, CapabilityKind, Module},
    llm::ExpandedApplication,
    provider::{Candidate, Claude, Generation},
};

mod examples;
mod suite;

use crate::{
    cache::{self, CacheManifest},
    modules::Modules,
    project::ProjectConfig,
};

// ---------------------------------------------------------------------------
// ResolvedEntry
// ---------------------------------------------------------------------------

/// The result of resolving an entry file: expanded `.synapse` source
/// plus optional application metadata.
///
/// ```
/// # use axon::build::ResolvedEntry;
/// let r = ResolvedEntry {
///     synapse_source: String::new(),
///     app_meta: None,
///     rust_crates: vec![],
///     capabilities: vec![],
///     generated_modules: std::collections::HashMap::new(),
/// };
/// assert!(r.app_meta.is_none());
/// ```
pub struct ResolvedEntry {
    /// The `.synapse` source code (possibly expanded from `.intent`).
    pub synapse_source: String,
    /// Application metadata when the entry is an `.intent` application.
    pub app_meta: Option<AppMeta>,
    /// Rust crate dependency specs extracted from capabilities.
    pub rust_crates: Vec<CrateSpec>,
    /// Declared capabilities from the application block.
    pub capabilities: Vec<intent::ast::CapabilityDef>,
    /// Generated `.synapse` modules from `new module` capabilities,
    /// keyed by module name.
    pub generated_modules: HashMap<String, String>,
}

// ---------------------------------------------------------------------------
// Target Paths
// ---------------------------------------------------------------------------

/// Derives the stem from the entry filename (e.g. `src/main.intent` -> `main`).
fn entry_stem(config: &ProjectConfig) -> String {
    Path::new(&config.build.entry)
        .file_stem()
        .map_or_else(|| "main".to_owned(), |s| s.to_string_lossy().into_owned())
}

/// Returns the path to the compiled binary under `target/bin/`.
///
/// ```
/// # use axon::build::binary_path;
/// let p = binary_path(std::path::Path::new("/tmp/proj"), "demo");
/// assert_eq!(p, std::path::Path::new("/tmp/proj/target/bin/demo"));
/// ```
pub fn binary_path(dir: &Path, project_name: &str) -> PathBuf {
    dir.join("target/bin").join(project_name)
}

/// Creates the target subdirectories for build artifacts.
fn create_target_dirs(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir.join("target/synapse"))?;
    fs::create_dir_all(dir.join("target/rust/src"))?;
    fs::create_dir_all(dir.join("target/bin"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------

/// Compiles a Synapse project to a binary.
///
/// All intermediate artifacts are written to `target/`:
/// - `target/synapse/<stem>.synapse`: expanded `.synapse` source
/// - `target/rust/src/<name>.rs`: emitted Rust for each module
/// - `target/rust/src/main.rs`: emitted Rust for the entry file
/// - `target/bin/<project-name>`: compiled binary
///
/// A forced build discards automatic cache entries and preserves replay records.
/// Otherwise, the build is skipped if all hashes match and the
/// binary still matches the last successful build. Cargo projects
/// always involve Cargo so local dependency changes take effect.
///
/// ```
/// # use axon::{build::{build, binary_path}, project::{scaffold,load_config}};
/// # let dir = tempfile::tempdir()?;
/// let root = dir.path().join("demo");
/// scaffold(&root)?;
/// let mut config = load_config(&root)?;
/// build(&root, &config, false, false)?;
/// assert!(binary_path(&root, "demo").is_file());
/// config.project.name = "invalid/name".into();
/// assert!(build(&root, &config, false, false).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error if any compilation step fails.
#[allow(clippy::print_stderr)]
pub fn build(dir: &Path, config: &ProjectConfig, use_llm: bool, force: bool) -> Result<(), Box<dyn std::error::Error>> {
    let name = &config.project.name;
    if Path::new(name).file_name().is_none_or(|file| file != name.as_str()) {
        return Err("project name must be a single filename".into());
    }
    if force {
        cache::forget_build(dir)?;
    } else if cache::matches_build(dir, config, Some(use_llm)) {
        eprintln!("up to date");
        return Ok(());
    }

    let mut prepared = prepare(dir, config, use_llm)?;
    let pending = compile_entry(dir, config, &mut prepared, None)?;
    let output = binary_path(dir, &config.project.name);
    prepared.manifest.output.binary = pending.publish(&output)?;
    prepared.manifest.output.binary_path = output.to_string_lossy().into_owned();
    cache::save_manifest(dir, &prepared.manifest)?;
    eprintln!("  built: target/bin/{}", config.project.name);
    Ok(())
}

/// Compile the same wrapper and resolved module graph for builds and tests.
/// A scratch directory isolates test artifacts without moving dependency paths.
fn compile_entry(
    dir: &Path,
    config: &ProjectConfig,
    prepared: &mut Prepared,
    scratch: Option<&Path>,
) -> Result<PendingBinary, Box<dyn std::error::Error>> {
    let Prepared {
        entry,
        modules,
        typed,
        manifest,
        ..
    } = prepared;
    let target = scratch.unwrap_or(dir);
    create_target_dirs(target)?;
    let stem = entry_stem(config);
    if scratch.is_none() && config.build.entry.ends_with(".intent") {
        fs::write(
            target.join(format!("target/synapse/{stem}.synapse")),
            &entry.synapse_source,
        )?;
        write_generated(target, &entry.generated_modules)?;
    }
    modules.emit(target, typed)?;
    let rust = match &entry.app_meta {
        Some(meta) => cortex::emitter::emit_with_application(typed, meta),
        None => cortex::emitter::emit(typed),
    };
    let path = if manifest.uses_cargo || !modules.apis.is_empty() {
        target.join("target/rust/src/main.rs")
    } else {
        target.join(format!("target/rust/{stem}.rs"))
    };
    fs::write(&path, &rust)?;
    if scratch.is_none() {
        eprintln!("  rust -> {}", path.display());
    }
    let pending = PendingBinary::new(target)?;
    if manifest.uses_cargo {
        compile_with_cargo(dir, &config.project.name, &mut entry.rust_crates, &pending, scratch)?;
    } else {
        compile_native(&path, &pending.0)?;
    }
    manifest.output.rust = cache::hash_string(&rust);
    Ok(pending)
}

/// Both project and example binaries use the same native compiler settings.
fn compile_native(path: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new("rustc")
        .args(cortex::NATIVE_RUSTC_ARGS)
        .arg(path)
        .arg("-o")
        .arg(output)
        .status()?;
    if !status.success() {
        return Err("rustc compilation failed".into());
    }
    Ok(())
}

/// Materialize every generated source, including on an expansion cache hit.
fn write_generated(dir: &Path, sources: &HashMap<String, String>) -> Result<(), std::io::Error> {
    for (name, source) in sources {
        fs::write(dir.join(format!("target/synapse/{name}.synapse")), source)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cargo Build Pipeline
// ---------------------------------------------------------------------------

/// A compiler must produce a new, nonempty file before replacing an executable.
struct PendingBinary(PathBuf);

impl PendingBinary {
    /// Reserve a unique output in the destination directory for an atomic rename.
    fn new(dir: &Path) -> std::io::Result<Self> {
        /// Distinguishes multiple builds in the same process.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("target/bin/.axon-{}-{id}", std::process::id()));
        fs::File::create_new(&path)?;
        Ok(Self(path))
    }

    /// Verify the compiler produced an artifact before updating the successful build record.
    fn publish(self, destination: &Path) -> Result<String, Box<dyn std::error::Error>> {
        if self.0.metadata()?.len() == 0 {
            return Err("compiler produced no executable".into());
        }
        let hash = cache::hash_file(&self.0)?;
        fs::rename(&self.0, destination)?;
        Ok(hash)
    }
}

impl Drop for PendingBinary {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}

/// Resolve local dependencies from the project, independent of the generated manifest location.
fn resolve_crate_paths(dir: &Path, specs: &mut [CrateSpec]) -> Result<(), Box<dyn std::error::Error>> {
    for spec in specs {
        if let Some(path) = &mut spec.path {
            if spec.git.is_some() {
                return Err(format!("crate '{}' specifies both path and git", spec.name).into());
            }
            let absolute = dir
                .join(&*path)
                .canonicalize()
                .map_err(|error| format!("cannot resolve crate '{}': {error}", spec.name))?;
            *path = absolute
                .into_os_string()
                .into_string()
                .map_err(|_| "crate path must be UTF-8")?;
        }
    }
    Ok(())
}

/// Cargo builds the dependencies and passes the link destination only to the
/// selected binary. Its target directory and build triple can vary independently.
fn compile_with_cargo(
    dir: &Path,
    project_name: &str,
    rust_crates: &mut [CrateSpec],
    pending: &PendingBinary,
    scratch: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    resolve_crate_paths(dir, rust_crates)?;
    let cargo_dir = scratch.unwrap_or(dir).join("target/rust");
    let manifest = cortex::emitter::generate_cargo_toml(project_name, rust_crates);
    fs::write(cargo_dir.join("Cargo.toml"), manifest)?;

    // Cargo runs rustc in the package root. A relative path also keeps
    // project directory commas out of rustc's comma-delimited --emit syntax.
    let filename = pending
        .0
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid output path")?;
    let mut command = Command::new("cargo");
    if let Some(root) = scratch {
        command.arg("--offline").env("CARGO_TARGET_DIR", root.join("cargo"));
    }
    let status = command
        .args(["rustc", "--release", "--bin", project_name, "--", "--emit"])
        .arg(format!("link=../bin/{filename}"))
        .current_dir(&cargo_dir)
        .status()?;
    if !status.success() {
        return Err("cargo build failed".into());
    }
    Ok(())
}

/// Extracts [`CrateSpec`] entries from application capabilities.
///
/// Filters capabilities to `ImportRustCrate` variants and converts each
/// [`RustCrateSpec`] to a [`CrateSpec`].
///
/// ```
/// # use intent::ast::*;
/// # use axon::build::extract_rust_crate_specs;
/// let caps = vec![
///     CapabilityDef {
///         name: "builtins".to_owned(),
///         kind: CapabilityKind::Import { path: None },
///     },
///     CapabilityDef {
///         name: "serde_json".to_owned(),
///         kind: CapabilityKind::ImportRustCrate {
///             spec: RustCrateSpec {
///                 name: "serde_json".to_owned(),
///                 version: Some("1.0.140".to_owned()),
///                 path: None,
///                 git: None,
///             },
///         },
///     },
/// ];
/// let specs = extract_rust_crate_specs(&caps);
/// assert_eq!(specs.len(), 1);
/// assert_eq!(specs[0].name, "serde_json");
/// ```
///
/// [`CrateSpec`]: cortex::emitter::CrateSpec
/// [`RustCrateSpec`]: intent::ast::RustCrateSpec
pub fn extract_rust_crate_specs(capabilities: &[intent::ast::CapabilityDef]) -> Vec<CrateSpec> {
    capabilities
        .iter()
        .filter_map(|cap| {
            if let CapabilityKind::ImportRustCrate { spec } = &cap.kind {
                Some(CrateSpec {
                    name: spec.name.clone(),
                    version: spec.version.clone(),
                    path: spec.path.clone(),
                    git: spec.git.clone(),
                })
            } else {
                None
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Check
// ---------------------------------------------------------------------------

/// Type-checks the entry file without emitting Rust.
///
/// Supports both `.synapse` and `.intent` entry files. Only imported
/// siblings are checked, including transitive imports.
///
/// ```
/// # use axon::{build::check_only,project::{scaffold,load_config}};
/// # let tmp = tempfile::tempdir()?;
/// let root = tmp.path().join("demo");
/// scaffold(&root)?;
/// let config = load_config(&root)?;
/// std::fs::write(
///     root.join("src/main.synapse"),
///     "import math\nvalue n = math.answer",
/// )?;
/// assert!(check_only(&root, &config, false).is_err());
/// std::fs::write(root.join("src/math.synapse"), "pub value answer = 42")?;
/// std::fs::write(root.join("src/unused.synapse"), "invalid")?;
/// check_only(&root, &config, false)?;
/// assert!(!root.join("target").exists());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error if type-checking fails.
#[allow(clippy::print_stderr)]
pub fn check_only(dir: &Path, config: &ProjectConfig, use_llm: bool) -> Result<(), Box<dyn std::error::Error>> {
    prepare(dir, config, use_llm)?;
    eprintln!("ok");
    Ok(())
}

/// Run typed examples, filter properties or application cases, returning the number passed.
///
/// A temporary executable calls each capability or pipeline directly, or runs
/// an application with its normal CLI wrapper. Optional project cases live
/// in `examples.toml`. Application dependencies must be available offline.
/// Example runs leave the project executable and build manifest untouched.
///
/// ```
/// # use axon::{build::test, project::{load_config, scaffold}};
/// # let tmp = tempfile::tempdir()?;
/// let root = tmp.path().join("demo");
/// scaffold(&root)?;
/// let mut config = load_config(&root)?;
/// config.build.entry = "src/math.intent".into();
/// let source = "module math:\n  capability fact:\n    input: Int n\n    output: Int\n    intent: factorial\n    examples:\n      - fact(3) -> 6";
/// std::fs::write(root.join(&config.build.entry), source)?;
/// assert_eq!(test(&root, &config, false)?, 1);
/// assert!(!root.join("target").exists());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error for absent examples, failed preparation or compilation,
/// a mismatched result, an abnormal exit or a timeout.
pub fn test(dir: &Path, config: &ProjectConfig, use_llm: bool) -> Result<usize, Box<dyn std::error::Error>> {
    let mut claude = Claude::default();
    test_with(
        dir,
        config,
        &mut Generation::new(true, use_llm.then_some(&mut claude)),
        TestMode::Cached,
    )
}

/// Which expansion to check and run against the current examples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestMode {
    /// Reuse a matching checked expansion or generate one.
    Cached,
    /// Discard the automatic entry before generating a new expansion.
    Fresh,
    /// Recheck the last passing expansion without any generation or cache writes.
    Replay,
}

/// Run the current examples with explicit generation and cache settings.
/// Replay ignores generation settings and never calls a provider.
/// Enable [example repair] to allow one failed inline example to request
/// a correction if generation has not already used the opportunity.
///
/// [example repair]: intent::provider::Generation::with_example_repair
///
/// ```
/// # use axon::{build::{test_with, TestMode}, project::{load_config, scaffold}};
/// # use intent::provider::{Fixture, Generation};
/// # let tmp = tempfile::tempdir()?;
/// let root = tmp.path().join("demo");
/// scaffold(&root)?;
/// let mut config = load_config(&root)?;
/// config.build.entry = "src/main.intent".into();
/// std::fs::write(
///     root.join(&config.build.entry),
///     "application demo:\n  intent: return seven",
/// )?;
/// std::fs::write(
///     root.join("examples.toml"),
///     "[[application]]\nstdout=\"7\\n\"\nstderr=''\nstatus=0",
/// )?;
/// let mut fixture = Fixture::new(["function main() -> Int\n  returns 7"]);
/// let mut generation = Generation::new(false, Some(&mut fixture));
/// assert_eq!(
///     test_with(&root, &config, &mut generation, TestMode::Fresh)?,
///     1
/// );
/// assert_eq!(
///     test_with(
///         &root,
///         &config,
///         &mut Generation::new(false, None),
///         TestMode::Replay
///     )?,
///     1
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns the same errors as [`test()`], or an error when replay has no
/// intact passing record for this entry.
pub fn test_with(
    dir: &Path,
    config: &ProjectConfig,
    generation: &mut Generation<'_>,
    mode: TestMode,
) -> Result<usize, Box<dyn std::error::Error>> {
    generation.candidate = Candidate::default();
    let mut prepared = prepare_for(dir, config, generation, Purpose::Test(mode))?;
    let mut cargo_lock = None;
    let count = if prepared.entry.app_meta.is_some() {
        let scratch = tempfile::tempdir()?;
        let binary = compile_entry(dir, config, &mut prepared, Some(scratch.path()))?;
        prepared.manifest.output.binary = cache::hash_file(&binary.0)?;
        if prepared.manifest.uses_cargo {
            cargo_lock = Some(cache::hash_file(&scratch.path().join("target/rust/Cargo.lock"))?);
        }
        examples::run_application(dir, scratch.path(), &binary.0, &prepared.suite.application)?
    } else {
        test_modules(dir, &mut prepared, generation, mode)?
    };
    if mode != TestMode::Replay {
        cache::store_application(
            dir,
            &prepared.manifest,
            &generation.candidate,
            &prepared.entry.synapse_source,
            &prepared.entry.generated_modules,
            Some(cache::Passed {
                count,
                examples_toml: prepared.suite.sha256,
                cargo_lock,
            }),
        )?;
    }
    Ok(count)
}

/// Recompile and run the entire suite after a correction. Even a rejected
/// correction spends the candidate's allowance across automatic cache hits.
fn test_modules(
    dir: &Path,
    prepared: &mut Prepared,
    generation: &mut Generation<'_>,
    mode: TestMode,
) -> Result<usize, Box<dyn std::error::Error>> {
    let run = |typed: &TypedProgram, output: &mut cache::OutputHashes| {
        examples::run(
            &prepared.manifest.entry,
            typed,
            &prepared.definitions,
            &prepared.suite.filter,
            output,
        )
    };
    let report = run(&prepared.typed, &mut prepared.manifest.output)?;
    if mode == TestMode::Replay || report.visible.is_empty() {
        return report.finish();
    }
    let repair = intent::expander::repair_example(
        &prepared.definitions,
        &prepared.modules.apis,
        generation,
        &report.visible,
    );
    let correction = match repair {
        Ok(None) => return report.finish(),
        Ok(Some((expanded, typed))) => {
            prepared.entry.synapse_source = expanded.main_synapse;
            prepared.typed = typed;
            Ok(())
        },
        Err(error) => Err(error),
    };
    drop(report);
    prepared.manifest.output = cache::OutputHashes::default();
    prepared.manifest.output.expansion = cache::store_application(
        dir,
        &prepared.manifest,
        &generation.candidate,
        &prepared.entry.synapse_source,
        &prepared.entry.generated_modules,
        None,
    )?;
    correction?;
    eprintln!("retesting all examples after repair");
    run(&prepared.typed, &mut prepared.manifest.output)?.finish()
}

/// Tests need visible cases from the same source snapshot as the expansion.
#[derive(Clone, Copy)]
enum Purpose {
    /// Check or build, regardless of example coverage.
    Compile,
    /// Require cases before asking a model for code.
    Test(TestMode),
}

/// Checked sources and their input digests travel together until compilation succeeds.
struct Prepared {
    /// Validated declarations, including the only examples eligible for repair.
    definitions: Vec<Module>,
    /// Additional project cases kept separate from the model input.
    suite: suite::Suite,
    /// Source text and application wrapper settings.
    entry: ResolvedEntry,
    /// Implementations reachable from this entry.
    modules: Modules,
    /// Checked entry ready for the Rust emitter.
    typed: TypedProgram,
    /// Input snapshot. Only a successful build may publish this record.
    manifest: CacheManifest,
}

/// Static checks and builds accept projects without examples.
fn prepare(dir: &Path, config: &ProjectConfig, use_llm: bool) -> Result<Prepared, Box<dyn std::error::Error>> {
    let mut claude = Claude::default();
    prepare_for(
        dir,
        config,
        &mut Generation::new(true, use_llm.then_some(&mut claude)),
        Purpose::Compile,
    )
}

/// Resolve dependencies and type-check the same snapshot for every command.
fn prepare_for(
    dir: &Path,
    config: &ProjectConfig,
    generation: &mut Generation<'_>,
    purpose: Purpose,
) -> Result<Prepared, Box<dyn std::error::Error>> {
    let entry = &config.build.entry;
    let path = dir.join(entry);
    let source = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut manifest = CacheManifest::new(config, &source, generation);
    let replay = matches!(purpose, Purpose::Test(TestMode::Replay));
    let mut modules = Modules::default();
    if !entry.ends_with(".intent") {
        if matches!(purpose, Purpose::Test(_)) {
            return Err(format!("{entry}: no examples found, select an .intent entry").into());
        }
        let program = cortex::parser::parse(&cortex::lexer::lex(&source)?)?;
        modules.imports(dir, Path::new(entry), &program, &mut manifest)?;
        let typed = cortex::checker::check_with_modules(&program, &modules.apis)?;
        return Ok(Prepared {
            definitions: Vec::new(),
            suite: suite::Suite::default(),
            entry: ResolvedEntry {
                synapse_source: source,
                app_meta: None,
                rust_crates: vec![],
                capabilities: vec![],
                generated_modules: HashMap::new(),
            },
            modules,
            typed,
            manifest,
        });
    }

    let program = parse_intent(&source, replay || generation.provider.is_some())?;
    let application = program.applications.first();
    let suite = match purpose {
        Purpose::Compile => suite::Suite::default(),
        Purpose::Test(_) => suite::Suite::load(dir, entry, &program)?,
    };
    let caps = application.map_or(&[][..], |app| app.capabilities.as_slice());
    modules.capabilities(dir, caps, &mut manifest)?;
    let rust_crates = extract_rust_crate_specs(caps);
    manifest.uses_cargo = !rust_crates.is_empty();
    let stem = entry_stem(config);
    let generated = caps.iter().filter(|cap| cap.kind == CapabilityKind::NewModule);
    if generated
        .clone()
        .any(|cap| cap.name == stem || cap.name == "main" || modules.apis.contains_key(&cap.name))
    {
        return Err("generated module conflicts with an existing source".into());
    }
    let cached = if matches!(purpose, Purpose::Test(TestMode::Fresh)) {
        cache::forget_expansion(dir, entry)?;
        None
    } else {
        cache::cached_application(dir, &manifest, replay)
    };
    let (expanded, typed) = if let Some((cached, digest, candidate)) = cached {
        generation.candidate = candidate;
        if replay {
            eprintln!("replaying saved expansion against current inputs and examples");
        } else if matches!(purpose, Purpose::Test(_)) {
            eprintln!("expansion cache hit");
        }
        if cached.modules.len() != generated.clone().count()
            || generated.clone().any(|cap| !cached.modules.contains_key(&cap.name))
        {
            return Err("saved modules do not match the current application".into());
        }
        modules.generated(&cached.modules, caps)?;
        let typed = cortex::compile_check_with_modules(&cached.main_synapse, &modules.apis)?;
        if let Some(app) = application {
            intent::llm::validate_application_output(app, &typed)?;
        } else {
            intent::expander::validate_module_output(&program, &typed)?;
        }
        manifest.output.expansion = digest;
        (cached, typed)
    } else {
        if replay {
            return Err(format!("{entry}: no intact passing expansion to replay").into());
        }
        if matches!(purpose, Purpose::Test(_)) {
            eprintln!("fresh expansion");
        }
        let (expanded, typed) = intent::expander::expand_with(&program, &modules.apis, generation)?;
        modules.generated(&expanded.modules, caps)?;
        manifest.output.expansion = cache::store_application(
            dir,
            &manifest,
            &generation.candidate,
            &expanded.main_synapse,
            &expanded.modules,
            None,
        )?;
        (expanded, typed)
    };
    let app_meta = application.map(to_app_meta);
    Ok(Prepared {
        suite,
        definitions: program.modules,
        entry: ResolvedEntry {
            synapse_source: expanded.main_synapse,
            app_meta,
            rust_crates,
            capabilities: program
                .applications
                .into_iter()
                .next()
                .map_or_else(Vec::new, |app| app.capabilities),
            generated_modules: expanded.modules,
        },
        modules,
        typed,
        manifest,
    })
}

/// Reject unsupported template-only applications before resolving files or loading caches.
fn parse_intent(source: &str, use_llm: bool) -> Result<intent::ast::IntentProgram, Box<dyn std::error::Error>> {
    let program = intent::parser::parse(&intent::lexer::lex(source)?)?;
    intent::validator::validate_for_expansion(&program)?;
    if !use_llm && !program.applications.is_empty() {
        return Err(intent::error::IntentError::LlmUnavailable {
            message: "application expansion requires LLM (remove --no-llm)".to_owned(),
        }
        .into());
    }
    Ok(program)
}

/// Converts an intent [`Application`] to a cortex [`AppMeta`].
///
/// Maps each [`FlagDef`], [`PositionalDef`], and [`EnvVar`] from the
/// intent AST to its cortex emitter counterpart.
///
/// ```
/// # use intent::ast::*;
/// # use axon::build::to_app_meta;
/// let app = Application {
///     name: "demo".to_owned(),
///     args: ArgsDef {
///         verb: Some("action".to_owned()),
///         flags: vec![FlagDef {
///             long_name: "verbose".to_owned(),
///             default: None,
///             ty: None,
///         }],
///         positionals: vec![PositionalDef {
///             binding: "file".to_owned(),
///             ty: "String".to_owned(),
///         }],
///     },
///     capabilities: vec![],
///     environment: vec![EnvVar {
///         binding: "key".to_owned(),
///         default: None,
///         ty: "String".to_owned(),
///         var_name: "API_KEY".to_owned(),
///     }],
///     intent: StructuredIntent {
///         description: "do something".to_owned(),
///         properties: vec![],
///     },
/// };
/// let meta = to_app_meta(&app);
/// assert_eq!(meta.verb.as_deref(), Some("action"));
/// assert_eq!(meta.flags.len(), 1);
/// assert_eq!(meta.positionals.len(), 1);
/// assert_eq!(meta.env_vars.len(), 1);
/// ```
///
/// [`Application`]: intent::ast::Application
/// [`AppMeta`]: cortex::emitter::AppMeta
/// [`FlagDef`]: intent::ast::FlagDef
/// [`PositionalDef`]: intent::ast::PositionalDef
/// [`EnvVar`]: intent::ast::EnvVar
pub fn to_app_meta(app: &Application) -> AppMeta {
    AppMeta {
        verb: app.args.verb.clone(),
        flags: app
            .args
            .flags
            .iter()
            .map(|f| AppFlag {
                long_name: f.long_name.clone(),
                default: f.default.clone(),
                ty: f.ty.clone(),
            })
            .collect(),
        positionals: app
            .args
            .positionals
            .iter()
            .map(|p| AppPositional {
                binding: p.binding.clone(),
                ty: p.ty.clone(),
            })
            .collect(),
        env_vars: app
            .environment
            .iter()
            .map(|e| AppEnvVar {
                binding: e.binding.clone(),
                default: e.default.clone(),
                ty: e.ty.clone(),
                var_name: e.var_name.clone(),
            })
            .collect(),
    }
}

/// Expands an intent source string to valid `.synapse` source.
///
/// # Errors
///
/// Returns an error if lexing, parsing, or expansion fails.
pub fn expand_intent_source(source: &str, use_llm: bool) -> Result<String, Box<dyn std::error::Error>> {
    let mut claude = Claude::default();
    let mut generation = Generation::new(true, use_llm.then_some(&mut claude));
    Ok(expand_at(Path::new("."), source, &mut generation)?.main_synapse)
}

/// Expand an intent file with project-relative imports, or file-relative
/// imports when run outside a project.
///
/// # Errors
///
/// Returns an error for unreadable inputs, unresolved imports or invalid intent.
///
/// ```
/// # use axon::build::expand_intent_file;
/// # let dir = tempfile::tempdir()?;
/// let path = dir.path().join("main.intent");
/// std::fs::write(&path, "module math:\n  capability main:\n    input: Int n\n    output: Int\n    intent: factorial of n")?;
/// assert!(expand_intent_file(&path, false)?.contains("function main"));
/// std::fs::write(&path, "application demo:\n  intent: hello")?;
/// assert!(expand_intent_file(&path, false).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn expand_intent_file(path: &Path, use_llm: bool) -> Result<String, Box<dyn std::error::Error>> {
    let mut claude = Claude::default();
    let mut generation = Generation::new(true, use_llm.then_some(&mut claude));
    Ok(expand_intent_file_with(path, &mut generation)?.main_synapse)
}

/// Resolve the file's imports and return a fresh expansion, including generated
/// modules. This operation never consults or updates the build cache.
///
/// ```
/// # use axon::build::expand_intent_file_with;
/// # use intent::provider::{Fixture, Generation};
/// # let dir = tempfile::tempdir()?;
/// let path = dir.path().join("demo.intent");
/// std::fs::write(&path, "application demo:\n  intent: exit successfully")?;
/// let mut fixture = Fixture::new(["function main() -> Int\n  returns 0"]);
/// let mut generation = Generation::new(false, Some(&mut fixture));
/// let expanded = expand_intent_file_with(&path, &mut generation)?;
/// assert!(expanded.main_synapse.contains("returns 0"));
/// assert_eq!(generation.candidate.calls(), 1);
/// std::fs::write(&path, "invalid")?;
/// assert!(expand_intent_file_with(&path, &mut generation).is_err());
/// assert_eq!(generation.candidate.calls(), 0);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns an error on invalid input, unresolved imports or failed expansion.
pub fn expand_intent_file_with(
    path: &Path,
    generation: &mut Generation<'_>,
) -> Result<ExpandedApplication, Box<dyn std::error::Error>> {
    generation.candidate = Candidate::default();
    let dir = if Path::new("synapse.toml").is_file() {
        Path::new(".")
    } else {
        path.parent().unwrap_or(Path::new("."))
    };
    expand_at(dir, &fs::read_to_string(path)?, generation)
}

/// Resolve application imports without publishing any build artifacts.
fn expand_at(
    dir: &Path,
    source: &str,
    generation: &mut Generation<'_>,
) -> Result<ExpandedApplication, Box<dyn std::error::Error>> {
    let program = parse_intent(source, generation.provider.is_some())?;
    let mut modules = Modules::default();
    if let Some(app) = program.applications.first() {
        modules.capabilities(dir, &app.capabilities, &mut CacheManifest::default())?;
    }
    Ok(intent::expander::expand_with(&program, &modules.apis, generation)?.0)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use intent::ast::{CapabilityDef, CapabilityKind, RustCrateSpec};

    use super::*;

    #[test]
    fn publication_requires_new_compiler_output() {
        let root = tempfile::tempdir().unwrap();
        create_target_dirs(root.path()).unwrap();
        let output = binary_path(root.path(), "demo");
        fs::write(&output, "old").unwrap();
        let pending = PendingBinary::new(root.path()).unwrap();
        let path = pending.0.clone();
        assert!(pending.publish(&output).is_err());
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(&output).unwrap(), "old");
        let next = PendingBinary::new(root.path()).unwrap();
        fs::write(&next.0, "new").unwrap();
        assert_eq!(next.publish(&output).unwrap(), cache::hash_string("new"));
        assert_eq!(fs::read_to_string(&output).unwrap(), "new");
    }

    #[test]
    fn crate_paths_are_project_relative_and_have_a_single_source() {
        let root = tempfile::tempdir().unwrap();
        let mut specs = [CrateSpec {
            name: "demo".into(),
            version: None,
            path: Some("dep".into()),
            git: None,
        }];
        assert!(resolve_crate_paths(root.path(), &mut specs).is_err());
        let dep = root.path().join("dep");
        fs::create_dir(&dep).unwrap();
        resolve_crate_paths(root.path(), &mut specs).unwrap();
        assert_eq!(specs[0].path.as_deref(), dep.canonicalize().unwrap().to_str());
        specs[0].git = Some("example".into());
        assert!(resolve_crate_paths(root.path(), &mut specs).is_err());
    }

    #[test]
    fn extract_rust_crate_specs_filters_correctly() {
        let caps = vec![
            CapabilityDef {
                name: "builtins".to_owned(),
                kind: CapabilityKind::Import { path: None },
            },
            CapabilityDef {
                name: "json".to_owned(),
                kind: CapabilityKind::ImportRustCrate {
                    spec: RustCrateSpec {
                        name: "serde_json".to_owned(),
                        version: Some("1.0.140".to_owned()),
                        path: None,
                        git: None,
                    },
                },
            },
            CapabilityDef {
                name: "weather".to_owned(),
                kind: CapabilityKind::NewModule,
            },
        ];
        let specs = extract_rust_crate_specs(&caps);
        assert_eq!(specs.len(), 1, "only RustCrate capability extracted");
        assert_eq!(specs[0].name, "serde_json");
        assert_eq!(specs[0].version.as_deref(), Some("1.0.140"), "version is preserved");
    }

    #[test]
    fn extract_rust_crate_specs_empty_when_no_crates() {
        let caps = vec![
            CapabilityDef {
                name: "builtins".to_owned(),
                kind: CapabilityKind::Import { path: None },
            },
            CapabilityDef {
                name: "helper".to_owned(),
                kind: CapabilityKind::Import {
                    path: Some("helper.rs".to_owned()),
                },
            },
        ];
        let specs = extract_rust_crate_specs(&caps);
        assert!(specs.is_empty(), "no rust crate specs from non-crate capabilities");
    }

    #[test]
    fn extract_rust_crate_specs_multiple_crates() {
        let caps = vec![
            CapabilityDef {
                name: "json".to_owned(),
                kind: CapabilityKind::ImportRustCrate {
                    spec: RustCrateSpec {
                        name: "serde_json".to_owned(),
                        version: Some("1.0.140".to_owned()),
                        path: None,
                        git: None,
                    },
                },
            },
            CapabilityDef {
                name: "local".to_owned(),
                kind: CapabilityKind::ImportRustCrate {
                    spec: RustCrateSpec {
                        name: "mylib".to_owned(),
                        version: None,
                        path: Some("../mylib".to_owned()),
                        git: None,
                    },
                },
            },
        ];
        let specs = extract_rust_crate_specs(&caps);
        assert_eq!(specs.len(), 2, "both crate specs extracted");
        assert_eq!(specs[0].name, "serde_json");
        assert_eq!(specs[1].name, "mylib");
        assert_eq!(specs[1].path.as_deref(), Some("../mylib"), "path is preserved");
    }

    #[test]
    fn extract_rust_crate_specs_preserves_git() {
        let caps = vec![CapabilityDef {
            name: "foo".to_owned(),
            kind: CapabilityKind::ImportRustCrate {
                spec: RustCrateSpec {
                    name: "foo".to_owned(),
                    version: None,
                    path: None,
                    git: Some("https://github.com/x/foo".to_owned()),
                },
            },
        }];
        let specs = extract_rust_crate_specs(&caps);
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].git.as_deref(),
            Some("https://github.com/x/foo"),
            "git url is preserved"
        );
    }

    #[test]
    fn cold_checks_and_cached_text_both_require_valid_source() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("demo");
        crate::project::scaffold(&root).unwrap();
        let mut config = crate::project::load_config(&root).unwrap();
        config.build.entry = "src/main.intent".to_owned();
        let path = root.join(&config.build.entry);
        let valid = "module math:\n  capability main:\n    input: Int n\n    output: Int\n    intent: factorial";
        fs::write(&path, format!("{valid}\n  pipeline invalid:\n    main(x, y)")).unwrap();
        assert!(prepare(&root, &config, false).is_err());
        fs::write(path, valid).unwrap();
        let result = prepare(&root, &config, false).unwrap();
        assert_eq!(
            result.typed,
            cortex::compile_check(&result.entry.synapse_source).unwrap()
        );
        let mut inputs = result.manifest;
        inputs.output = cache::OutputHashes::default();
        let invalid = ExpandedApplication {
            main_synapse: "value x = undefined".to_owned(),
            modules: HashMap::new(),
        };
        cache::store_application(
            &root,
            &inputs,
            &Candidate::default(),
            &invalid.main_synapse,
            &invalid.modules,
            None,
        )
        .unwrap();
        assert!(prepare(&root, &config, false).is_err());
        assert!(cache::load_manifest(&root).is_none());
    }

    #[test]
    fn imported_files_define_the_snapshot_and_cycles_are_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("demo");
        crate::project::scaffold(&root).unwrap();
        let config = crate::project::load_config(&root).unwrap();
        fs::write(root.join("src/main.synapse"), "import a\nvalue n = a.value1").unwrap();
        fs::write(root.join("src/a.synapse"), "import b\npub value value1 = b.answer").unwrap();
        fs::write(root.join("src/b.synapse"), "pub value answer = 42").unwrap();
        fs::write(root.join("src/archive.synapse"), "invalid").unwrap();
        let result = prepare(&root, &config, false).unwrap();
        assert_eq!(result.manifest.files.len(), 3);
        assert_eq!(result.modules.apis.len(), 2);
        fs::write(root.join("src/b.synapse"), "import a\npub value answer = 42").unwrap();
        assert!(
            prepare(&root, &config, false)
                .err()
                .unwrap()
                .to_string()
                .contains("a -> b -> a")
        );
    }

    fn emit_modules(dir: &Path, graph: &Modules) {
        graph
            .emit(
                dir,
                &mut TypedProgram {
                    declarations: vec![],
                    imports: vec![],
                },
            )
            .unwrap();
    }

    #[test]
    fn compile_capability_modules_emits_rust_and_api() {
        let dir = tempfile::tempdir().unwrap();
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_src).unwrap();

        let synapse_path = dir.path().join("lib/math.synapse");
        fs::create_dir_all(synapse_path.parent().unwrap()).unwrap();
        fs::write(
            &synapse_path,
            "pub function factorial(Int n) -> Int\n  returns match n\n    when 0 -> 1\n    otherwise -> n * factorial(n - 1)\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("lib/math.synapse".to_owned()),
            },
        }];

        let mut graph = Modules::default();
        graph
            .capabilities(dir.path(), &caps, &mut CacheManifest::default())
            .unwrap();
        emit_modules(dir.path(), &graph);

        assert_eq!(graph.apis.len(), 1, "one module API extracted");
        let api = &graph.apis["math"];
        assert_eq!(api.functions.len(), 1, "one pub function");
        assert_eq!(api.functions[0].name, "factorial");
        assert_eq!(api.functions[0].params.len(), 1, "factorial takes one param");
        assert_eq!(
            api.functions[0].return_type,
            cortex::ast::Type::Int,
            "factorial returns Int"
        );

        let emitted_rs = dir.path().join("target/rust/src/math.rs");
        assert!(emitted_rs.exists(), "emitted Rust file must exist");
        let rust_content = fs::read_to_string(&emitted_rs).unwrap();
        assert!(
            rust_content.contains("fn factorial(n: i64) -> i64"),
            "emitted Rust contains factorial function: {rust_content}"
        );
    }

    #[test]
    fn compile_capability_modules_skips_non_synapse() {
        let dir = tempfile::tempdir().unwrap();
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_src).unwrap();

        let caps = vec![
            CapabilityDef {
                name: "builtins".to_owned(),
                kind: CapabilityKind::Import { path: None },
            },
            CapabilityDef {
                name: "weather".to_owned(),
                kind: CapabilityKind::NewModule,
            },
        ];

        let mut graph = Modules::default();
        graph
            .capabilities(dir.path(), &caps, &mut CacheManifest::default())
            .unwrap();
        emit_modules(dir.path(), &graph);
        assert!(
            graph.apis.contains_key("builtins") && !target_src.join("builtins.rs").exists(),
            "builtins need an API but no source file"
        );
    }

    #[test]
    fn compile_capability_modules_skips_already_compiled() {
        let dir = tempfile::tempdir().unwrap();
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_src).unwrap();

        let synapse_path = dir.path().join("math.synapse");
        fs::write(
            &synapse_path,
            "pub function add(Int a, Int b) -> Int\n  returns a + b\n",
        )
        .unwrap();

        let caps = vec![CapabilityDef {
            name: "math".to_owned(),
            kind: CapabilityKind::Import {
                path: Some("math.synapse".to_owned()),
            },
        }];

        let mut graph = Modules::default();
        graph.apis.insert(
            "math".to_owned(),
            cortex::module::ModuleApi {
                values: vec![],
                name: "math".to_owned(),
                functions: vec![],
            },
        );

        graph
            .capabilities(dir.path(), &caps, &mut CacheManifest::default())
            .unwrap();
        emit_modules(dir.path(), &graph);
        assert!(
            graph.apis["math"].functions.is_empty(),
            "pre-existing API was not overwritten"
        );
    }

    #[test]
    fn compile_capability_modules_multiple_modules() {
        let dir = tempfile::tempdir().unwrap();
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_src).unwrap();

        fs::write(
            dir.path().join("math.synapse"),
            "pub function add(Int a, Int b) -> Int\n  returns a + b\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("utils.synapse"),
            "pub function negate(Int x) -> Int\n  returns 0 - x\n",
        )
        .unwrap();

        let caps = vec![
            CapabilityDef {
                name: "math".to_owned(),
                kind: CapabilityKind::Import {
                    path: Some("math.synapse".to_owned()),
                },
            },
            CapabilityDef {
                name: "utils".to_owned(),
                kind: CapabilityKind::Import {
                    path: Some("utils.synapse".to_owned()),
                },
            },
        ];

        let mut graph = Modules::default();
        graph
            .capabilities(dir.path(), &caps, &mut CacheManifest::default())
            .unwrap();
        emit_modules(dir.path(), &graph);

        assert_eq!(graph.apis.len(), 2, "both modules compiled");
        assert_eq!(graph.apis["math"].functions[0].name, "add");
        assert_eq!(graph.apis["utils"].functions[0].name, "negate");

        assert!(dir.path().join("target/rust/src/math.rs").exists(), "math.rs emitted");
        assert!(dir.path().join("target/rust/src/utils.rs").exists(), "utils.rs emitted");
    }

    #[test]
    fn compile_generated_modules_writes_and_extracts_api() {
        let dir = tempfile::tempdir().unwrap();
        let target_synapse = dir.path().join("target/synapse");
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_synapse).unwrap();
        fs::create_dir_all(&target_src).unwrap();

        let mut modules = HashMap::new();
        modules.insert(
            "calculator".to_owned(),
            "pub function factorial(Int n) -> Int\n  returns match n\n    when 0 -> 1\n    otherwise -> n * factorial(n - 1)\n".to_owned(),
        );

        let mut graph = Modules::default();
        graph.generated(&modules, &[]).unwrap();
        write_generated(dir.path(), &modules).unwrap();
        emit_modules(dir.path(), &graph);

        assert_eq!(graph.apis.len(), 1, "one module API extracted");
        let api = &graph.apis["calculator"];
        assert_eq!(api.functions.len(), 1, "one pub function");
        assert_eq!(api.functions[0].name, "factorial");

        assert!(
            dir.path().join("target/synapse/calculator.synapse").exists(),
            "synapse source written"
        );
        assert!(
            dir.path().join("target/rust/src/calculator.rs").exists(),
            "rust source emitted"
        );
    }

    #[test]
    fn compile_generated_modules_empty_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let modules: HashMap<String, String> = HashMap::new();
        let mut graph = Modules::default();
        graph.generated(&modules, &[]).unwrap();
        write_generated(dir.path(), &modules).unwrap();
        emit_modules(dir.path(), &graph);
        assert!(graph.apis.is_empty(), "no modules compiled from empty map");
    }

    #[test]
    fn compile_generated_modules_skips_existing() {
        let dir = tempfile::tempdir().unwrap();
        let target_synapse = dir.path().join("target/synapse");
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_synapse).unwrap();
        fs::create_dir_all(&target_src).unwrap();

        let mut modules = HashMap::new();
        modules.insert(
            "calc".to_owned(),
            "pub function add(Int a, Int b) -> Int\n  returns a + b\n".to_owned(),
        );

        let mut graph = Modules::default();
        graph.apis.insert(
            "calc".to_owned(),
            cortex::module::ModuleApi {
                values: vec![],
                name: "calc".to_owned(),
                functions: vec![],
            },
        );

        graph.generated(&modules, &[]).unwrap();
        write_generated(dir.path(), &modules).unwrap();
        emit_modules(dir.path(), &graph);
        assert!(
            graph.apis["calc"].functions.is_empty(),
            "pre-existing API was not overwritten"
        );
    }

    #[test]
    fn compile_generated_modules_multiple() {
        let dir = tempfile::tempdir().unwrap();
        let target_synapse = dir.path().join("target/synapse");
        let target_src = dir.path().join("target/rust/src");
        fs::create_dir_all(&target_synapse).unwrap();
        fs::create_dir_all(&target_src).unwrap();

        let mut modules = HashMap::new();
        modules.insert(
            "math".to_owned(),
            "pub function double(Int x) -> Int\n  returns x * 2\n".to_owned(),
        );
        modules.insert(
            "utils".to_owned(),
            "pub function negate(Int x) -> Int\n  returns 0 - x\n".to_owned(),
        );

        let mut graph = Modules::default();
        graph.generated(&modules, &[]).unwrap();
        write_generated(dir.path(), &modules).unwrap();
        emit_modules(dir.path(), &graph);

        assert_eq!(graph.apis.len(), 2, "both modules compiled");
        assert!(dir.path().join("target/rust/src/math.rs").exists(), "math.rs emitted");
        assert!(dir.path().join("target/rust/src/utils.rs").exists(), "utils.rs emitted");
    }
}
