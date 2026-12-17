use std::path::Path;

use serde::Deserialize;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Top-level project configuration from `synapse.toml`.
///
/// ```
/// # use axon::project::ProjectConfig;
/// let toml_str = r#"
/// [project]
/// name = "demo"
/// version = "0.1.0"
///
/// [build]
/// entry = "src/main.synapse"
/// "#;
/// let config: ProjectConfig = toml::from_str(toml_str).unwrap();
/// assert_eq!(config.project.name, "demo");
/// ```
#[derive(Debug, Deserialize)]
pub struct ProjectConfig {
    /// Project identity and version.
    pub project: ProjectMeta,
    /// Build settings.
    pub build: BuildConfig,
}

// ---------------------------------------------------------------------------
// Configuration Sections
// ---------------------------------------------------------------------------

/// Project metadata.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct ProjectMeta {
    /// Project name.
    pub name: String,
    /// Semantic version.
    pub version: String,
}

/// Build configuration.
#[derive(Debug, Deserialize)]
pub struct BuildConfig {
    /// Entry source file path relative to the project root.
    pub entry: String,
}

// ---------------------------------------------------------------------------
// Config Loading
// ---------------------------------------------------------------------------

/// Reads and parses `synapse.toml` from the given directory.
///
/// # Errors
///
/// Returns an error if the file cannot be read or parsed.
pub fn load_config(dir: &Path) -> Result<ProjectConfig, Box<dyn std::error::Error>> {
    let path = dir.join("synapse.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let config: ProjectConfig = toml::from_str(&text).map_err(|e| format!("invalid synapse.toml: {e}"))?;
    Ok(config)
}

/// Creates a fresh project using the last path component as its binary name.
///
/// # Errors
///
/// Returns an error if the destination exists, its name is invalid, or
/// creating the project files fails.
///
/// ```
/// # use axon::project::{load_config, scaffold};
/// # let dir = tempfile::tempdir()?;
/// let project = dir.path().join("my-app");
/// scaffold(&project)?;
/// assert_eq!(load_config(&project)?.project.name, "my-app");
/// assert!(scaffold(&project).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn scaffold(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid project name")?;
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("use letters, numbers, '-' or '_' in the project name".into());
    }
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(root).map_err(|e| format!("cannot create project '{}': {e}", root.display()))?;
    std::fs::create_dir(root.join("src"))?;
    std::fs::write(
        root.join("synapse.toml"),
        format!(
            "[project]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n\
             [build]\nentry = \"src/main.synapse\"\n"
        ),
    )?;
    std::fs::write(root.join("src/main.synapse"), "function main() -> Int\n  returns 0\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffold_preserves_existing_directories_and_rejects_invalid_names() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scaffold(dir.path()).is_err());
        let invalid = dir.path().join("bad\"name");
        assert!(scaffold(&invalid).is_err());
        assert!(!invalid.exists());
        let project = dir.path().join("nested/my-app");
        scaffold(&project).unwrap();
        assert_eq!(load_config(&project).unwrap().project.name, "my-app");
        assert!(project.join("src/main.synapse").is_file());
    }
}
