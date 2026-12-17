//! Resolve imported sources once for both checking and emission.

use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    fs,
    path::{Path, PathBuf},
};

use cortex::{
    ast::{Import, Program},
    module::{self, ModuleApi, ModuleMap},
    typed_ast::TypedProgram,
};
use intent::ast::{CapabilityDef, CapabilityKind};

use crate::{
    cache::{self, CacheManifest},
    capabilities,
};

/// All sources reside in a single flat Rust module namespace.
#[derive(Default)]
pub(crate) struct Modules {
    /// APIs checked before their importers.
    pub(crate) apis: ModuleMap,
    /// Resolved source files, including explicit path overrides.
    paths: BTreeMap<String, Binding>,
    /// Checked modules in deterministic output order.
    checked: BTreeMap<String, Source>,
    /// Modules on the current dependency path.
    visiting: Vec<String>,
}

/// A declared capability binds globally. Other imports resolve next to their importer.
struct Binding {
    /// Project-relative or absolute source path.
    path: PathBuf,
    /// An explicit capability overrides implicit sibling lookup.
    declared: bool,
}

/// A checked Synapse module or a Rust implementation read from disk.
enum Source {
    /// A typed module ready for emission.
    Synapse(TypedProgram),
    /// A Rust source file supplied by the project.
    Rust(String),
}

impl Modules {
    /// Register explicit bindings before following imports, regardless of declaration order.
    pub(crate) fn capabilities(
        &mut self,
        dir: &Path,
        caps: &[CapabilityDef],
        manifest: &mut CacheManifest,
    ) -> Result<(), Box<dyn Error>> {
        for cap in caps {
            let name = &cap.name;
            match &cap.kind {
                CapabilityKind::Import { path: None } if name == "builtins" => {
                    self.apis.insert(name.clone(), capabilities::builtin_api(name));
                },
                CapabilityKind::Import { path } => {
                    let path = match path {
                        Some(path) => PathBuf::from(path),
                        None => {
                            let synapse = PathBuf::from(format!("src/{name}.synapse"));
                            if dir.join(&synapse).is_file() {
                                synapse
                            } else {
                                manifest.absent.push(synapse);
                                PathBuf::from(format!("src/{name}.rs"))
                            }
                        },
                    };
                    self.paths.insert(name.clone(), Binding { path, declared: true });
                },
                CapabilityKind::ImportRustCrate { .. } | CapabilityKind::NewModule | CapabilityKind::NewCrate => {},
            }
        }
        for cap in caps {
            if self.paths.contains_key(&cap.name) {
                self.load_file(dir, &cap.name, manifest)?;
            }
        }
        Ok(())
    }

    /// Resolve only reachable imports. A source next to the importer may itself
    /// import siblings, even when its name sorts before its dependencies.
    pub(crate) fn imports(
        &mut self,
        dir: &Path,
        path: &Path,
        program: &Program,
        manifest: &mut CacheManifest,
    ) -> Result<(), Box<dyn Error>> {
        for import in &program.imports {
            if let Import::SynapseModule(name) = import {
                let sibling = path.with_file_name(format!("{name}.synapse"));
                if let Some(previous) = self.paths.get(name) {
                    if !previous.declared && previous.path != sibling {
                        return Err(format!(
                            "ambiguous module '{name}' in '{}' and '{}'",
                            previous.path.display(),
                            sibling.display()
                        )
                        .into());
                    }
                } else {
                    self.paths.insert(
                        name.clone(),
                        Binding {
                            path: sibling,
                            declared: false,
                        },
                    );
                }
                self.load_file(dir, name, manifest)?;
            }
        }
        Ok(())
    }

    /// Check a file after all of its dependencies have supplied their public APIs.
    fn load_file(&mut self, dir: &Path, name: &str, manifest: &mut CacheManifest) -> Result<(), Box<dyn Error>> {
        if self.apis.contains_key(name) {
            return Ok(());
        }
        self.enter(name)?;
        let path = self.paths[name].path.clone();
        let source = fs::read_to_string(dir.join(&path))
            .map_err(|e| format!("cannot resolve import '{name}' from '{}': {e}", path.display()))?;
        manifest
            .files
            .insert(path.to_string_lossy().into_owned(), cache::hash_string(&source));
        let (api, checked) = match path.extension().and_then(|ext| ext.to_str()) {
            Some("rs") => {
                let (functions, source) = capabilities::rust_module(source);
                (
                    ModuleApi {
                        name: name.to_owned(),
                        functions,
                        values: vec![],
                    },
                    Source::Rust(source),
                )
            },
            Some("synapse") => {
                let program = cortex::parser::parse(&cortex::lexer::lex(&source)?)?;
                self.imports(dir, &path, &program, manifest)?;
                let typed = cortex::checker::check_with_modules(&program, &self.apis)?;
                (module::extract_api(name, &typed), Source::Synapse(typed))
            },
            _ => return Err(format!("cannot determine type for import path '{}'", path.display()).into()),
        };
        self.finish(name, api, checked);
        Ok(())
    }

    /// Check the generated module set in dependency order on both fresh and cached expansions.
    pub(crate) fn generated(
        &mut self,
        modules: &HashMap<String, String>,
        caps: &[CapabilityDef],
    ) -> Result<(), Box<dyn Error>> {
        let mut names: Vec<_> = modules.keys().collect();
        names.sort();
        for name in names {
            self.load_generated(name, modules, caps)?;
        }
        Ok(())
    }

    /// Generated modules can only refer to the resolved project APIs and each other.
    fn load_generated(
        &mut self,
        name: &str,
        modules: &HashMap<String, String>,
        caps: &[CapabilityDef],
    ) -> Result<(), Box<dyn Error>> {
        if self.apis.contains_key(name) {
            return Ok(());
        }
        self.enter(name)?;
        let program = cortex::parser::parse(&cortex::lexer::lex(&modules[name])?)?;
        intent::guardrails::check_imports(&program.imports, caps)
            .map_err(|suggestions| intent::guardrails::format_suggestions(&suggestions))?;
        for import in &program.imports {
            if let Import::SynapseModule(dependency) = import {
                if modules.contains_key(dependency) {
                    self.load_generated(dependency, modules, caps)?;
                }
            }
        }
        let typed = cortex::checker::check_with_modules(&program, &self.apis)?;
        let api = intent::llm::generated_module_api(name, &typed)?;
        self.finish(name, api, Source::Synapse(typed));
        Ok(())
    }

    /// A module cannot occupy the Rust entry filename or depend on itself.
    fn enter(&mut self, name: &str) -> Result<(), Box<dyn Error>> {
        if name == "main" || name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(format!("invalid or reserved module name '{name}'").into());
        }
        if let Some(start) = self.visiting.iter().position(|n| n == name) {
            let path = self.visiting[start..].join(" -> ");
            return Err(format!("module import cycle: {path} -> {name}").into());
        }
        self.visiting.push(name.to_owned());
        Ok(())
    }

    /// Publish an API only once its implementation has been checked.
    fn finish(&mut self, name: &str, api: ModuleApi, checked: Source) {
        let last = self.visiting.pop();
        debug_assert_eq!(last.as_deref(), Some(name));
        self.apis.insert(name.to_owned(), api);
        self.checked.insert(name.to_owned(), checked);
    }

    /// Write sibling sources and declare the transitive set once at the crate root.
    pub(crate) fn emit(&self, dir: &Path, entry: &mut TypedProgram) -> Result<(), Box<dyn Error>> {
        entry
            .imports
            .retain(|import| !matches!(import, Import::SynapseModule(_)));
        for (name, source) in &self.checked {
            let path = dir.join(format!("target/rust/src/{name}.rs"));
            match source {
                Source::Synapse(typed) => fs::write(path, cortex::emitter::emit_module(typed))?,
                Source::Rust(rust) => fs::write(path, rust)?,
            }
            entry.imports.push(Import::SynapseModule(name.clone()));
        }
        Ok(())
    }
}
