//! Project-level regressions for local crates and Cargo executable discovery.
#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

/// Writes a local Claude stub returning a self-contained application.
fn stub_response(path: &Path, result: i64) {
    fs::write(
        path,
        format!("#!/bin/sh\nprintf 'pub function main() -> Int\\n  returns {result}\\n'\n"),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Builds offline from the project root, then reads Axon's published executable.
fn build_and_run(root: &Path, cargo_target: &Path, expected: &str) {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path =
        std::env::join_paths(std::iter::once(root.join("stub")).chain(std::env::split_paths(&inherited))).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_axon"))
        .args(["build", "--force"])
        .current_dir(root)
        .env("PATH", path)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", cargo_target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let executable = Command::new(root.join("target/bin/demo")).output().unwrap();
    assert!(executable.status.success());
    assert_eq!(String::from_utf8_lossy(&executable.stdout).trim(), expected);
}

#[test]
fn local_dependencies_publish_current_artifact_with_a_custom_cargo_target() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    for directory in ["src", "vendor/fixture_dep/src", "stub"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    fs::write(
        root.join("synapse.toml"),
        "[project]\nname = \"demo\"\nversion = \"0.1.0\"\n[build]\nentry = \"src/main.intent\"\n",
    )
    .unwrap();
    fs::write(
        root.join("vendor/fixture_dep/Cargo.toml"),
        "[package]\nname = \"fixture_dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.join("vendor/fixture_dep/src/lib.rs"), "").unwrap();
    let stub = root.join("stub/claude");
    for (dependency, target, result) in [
        (root.join("vendor/fixture_dep"), root.join("custom-cargo"), 1),
        (
            Path::new("vendor/fixture_dep").to_path_buf(),
            root.join("target/rust/target"),
            2,
        ),
        (
            Path::new("vendor/fixture_dep").to_path_buf(),
            root.join("custom-cargo"),
            3,
        ),
    ] {
        fs::write(root.join("src/main.intent"), format!(
            "application demo:\n  capabilities:\n    fixture_dep: import rust crate path \"{}\"\n  intent:\n    description: return a result\n    properties:\n      - uses fixture_dep to compute the result\n", dependency.display()
        )).unwrap();
        stub_response(&stub, result);
        build_and_run(root, &target, &result.to_string());
    }
    // A successful command without a linked artifact must preserve the last good binary.
    let cargo = root.join("stub/cargo");
    fs::write(&cargo, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(cargo, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_axon"))
        .arg("build")
        .current_dir(root)
        .env("PATH", root.join("stub"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("compiler produced no executable"));
    let old = Command::new(root.join("target/bin/demo")).output().unwrap();
    assert_eq!(old.stdout, b"3\n");
    assert_eq!(fs::read_dir(root.join("target/bin")).unwrap().count(), 1);
}

#[test]
fn registry_dependency_without_a_version_is_a_valid_cargo_manifest() {
    use cortex::emitter::{CrateSpec, generate_cargo_toml};
    let root = tempfile::tempdir().unwrap();
    let dependency = CrateSpec {
        name: "fixture_dep".into(),
        path: None,
        git: None,
        version: None,
    };
    let manifest = generate_cargo_toml("demo", &[dependency]);
    fs::write(root.path().join("Cargo.toml"), manifest).unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(root.path().join("src/main.rs"), "fn main() {}").unwrap();
    let result = Command::new("cargo")
        .current_dir(root.path())
        .args(["metadata", "--offline", "--no-deps", "--format-version", "1"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert!(String::from_utf8_lossy(&result.stdout).contains(r#""req":"*""#));
}
