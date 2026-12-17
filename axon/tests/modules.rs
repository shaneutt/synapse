//! Project-level regressions for module resolution and linking.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

/// Creates a project whose entry is relative to its root.
fn project(extension: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("synapse.toml"),
        format!("[project]\nname = \"demo\"\nversion = \"0.1.0\"\n[build]\nentry = \"src/main.{extension}\"\n"),
    )
    .unwrap();
    dir
}

/// Executes Axon from the project root with offline Cargo.
fn axon(dir: &Path, subcommand: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_axon"));
    command
        .current_dir(dir)
        .env("CARGO_NET_OFFLINE", "true")
        .arg(subcommand);
    let stub = dir.join("stub");
    if stub.is_dir() {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        command.env(
            "PATH",
            std::env::join_paths(std::iter::once(stub).chain(std::env::split_paths(&inherited))).unwrap(),
        );
    } else {
        command.arg("--no-llm");
    }
    command.output().unwrap()
}

/// Checks status while preserving the diagnostic for failed assertions.
fn succeeds(output: &Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// Checks the linked executable's stdout.
fn binary_prints(dir: &Path, expected: &str) {
    let output = Command::new(dir.join("target/bin/demo")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    succeeds(&output);
}

#[test]
fn sibling_dependencies_are_order_independent_and_share_values_and_lists() {
    for (provider, consumer) in [("aaa", "zzz"), ("zzz", "aaa")] {
        let project = project("synapse");
        let root = project.path();
        fs::write(
            root.join(format!("src/{provider}.synapse")),
            "pub value answer = 42\npub function numbers() -> List<Int>\n  returns Cons(answer, Nil)\n",
        )
        .unwrap();
        fs::write(
            root.join(format!("src/{consumer}.synapse")),
            format!("import {provider}\npub function relay() -> List<Int>\n  returns {provider}.numbers()\n"),
        )
        .unwrap();
        fs::write(root.join("src/main.synapse"), format!(
            "import {provider}\nimport {consumer}\npub function main() -> List<Int>\n  returns match {consumer}.relay()\n    when Nil -> Nil\n    otherwise -> {provider}.numbers()\n"
        )).unwrap();
        fs::write(root.join("src/unused.synapse"), "not valid Synapse").unwrap();
        succeeds(&axon(root, "check"));
        succeeds(&axon(root, "build"));
        binary_prints(root, "[42]");
    }
}

#[test]
fn reachable_changes_invalidate_the_binary_and_are_checked() {
    let project = project("synapse");
    let root = project.path();
    fs::write(
        root.join("src/main.synapse"),
        "import dependency\npub function main() -> Int\n  returns dependency.result()\n",
    )
    .unwrap();
    let dependency = root.join("src/dependency.synapse");
    for value in [1, 2] {
        fs::write(
            &dependency,
            format!("pub function result() -> Int\n  returns {value}\n"),
        )
        .unwrap();
        succeeds(&axon(root, "build"));
        binary_prints(root, &value.to_string());
    }
    fs::write(&dependency, "pub function result() -> Int\n  returns \"wrong\"\n").unwrap();
    assert!(!axon(root, "check").status.success());
    fs::remove_file(dependency).unwrap();
    assert!(!axon(root, "build").status.success());
}

#[test]
fn module_cycles_report_a_cycle() {
    let project = project("synapse");
    let root = project.path();
    fs::write(
        root.join("src/main.synapse"),
        "import first\npub function main() -> Int\n  returns first.result()\n",
    )
    .unwrap();
    fs::write(
        root.join("src/first.synapse"),
        "import second\npub function result() -> Int\n  returns second.result()\n",
    )
    .unwrap();
    fs::write(
        root.join("src/second.synapse"),
        "import first\npub function result() -> Int\n  returns first.result()\n",
    )
    .unwrap();
    let output = axon(root, "check");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("cycle") && error.contains("first") && error.contains("second"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn capability_imports_link_and_track_their_sources() {
    use std::os::unix::fs::PermissionsExt;

    for (spec, path, rust) in [
        ("import", "src/helper.synapse", false),
        ("import", "src/helper.rs", true),
        ("import lib/implementation.synapse", "lib/implementation.synapse", false),
        ("import lib/implementation.rs", "lib/implementation.rs", true),
    ] {
        let project = project("intent");
        let root = project.path();
        fs::create_dir(root.join("lib")).unwrap();
        fs::create_dir(root.join("stub")).unwrap();
        let claude = root.join("stub/claude");
        fs::write(
            &claude,
            "#!/bin/sh\nprintf 'import helper\\npub function main() -> Int\\n  returns helper.result()\\n'\n",
        )
        .unwrap();
        fs::set_permissions(claude, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("src/main.intent"), format!(
            "application demo:\n  capabilities:\n    helper: {spec}\n  intent:\n    description: compute a result\n    properties:\n      - uses helper to compute the result\n"
        )).unwrap();
        for value in [7, 9] {
            let source = if rust {
                format!("pub fn result() -> i64 {{ {value} }}\n")
            } else {
                format!("pub function result() -> Int\n  returns {value}\n")
            };
            fs::write(root.join(path), source).unwrap();
            succeeds(&axon(root, "build"));
            succeeds(&axon(root, "check"));
            binary_prints(root, &value.to_string());
        }
    }
}

#[test]
fn implicit_modules_in_different_directories_cannot_silently_alias() {
    use axon::capabilities::resolve_capability_apis;
    use intent::ast::{CapabilityDef, CapabilityKind};
    let root = tempfile::tempdir().unwrap();
    let mut caps = Vec::new();
    for (name, result) in [("one", 1), ("two", 2)] {
        let path = root.path().join(name);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("api.synapse"),
            "import shared\npub value answer = shared.answer",
        )
        .unwrap();
        fs::write(path.join("shared.synapse"), format!("pub value answer = {result}")).unwrap();
        caps.push(CapabilityDef {
            name: name.into(),
            kind: CapabilityKind::Import {
                path: Some(format!("{name}/api.synapse")),
            },
        });
    }
    let err = resolve_capability_apis(root.path(), &caps).unwrap_err();
    assert!(err.to_string().contains("ambiguous module 'shared'"));
    caps.push(CapabilityDef {
        name: "shared".into(),
        kind: CapabilityKind::Import {
            path: Some("one/shared.synapse".into()),
        },
    });
    assert_eq!(resolve_capability_apis(root.path(), &caps).unwrap().len(), 3);
}

#[cfg(unix)]
#[test]
fn rust_imports_adapt_borrowed_strings_and_exclude_incompatible_signatures() {
    use std::os::unix::fs::PermissionsExt;
    let project = project("intent");
    let root = project.path();
    fs::create_dir(root.join("stub")).unwrap();
    let claude = root.join("stub/claude");
    fs::write(
        &claude,
        "#!/bin/sh\nprintf 'import helper\\nfunction main() -> Int\\n  returns helper.show(\"ok\")\\n'\n",
    )
    .unwrap();
    fs::set_permissions(claude, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("src/main.intent"), "application demo:\n  capabilities:\n    helper: import\n  intent:\n    description: display\n    properties:\n      - uses helper to display the result\n").unwrap();
    fs::write(
        root.join("src/helper.rs"),
        "pub fn show(s: &str) { println!(\"{s}\"); }",
    )
    .unwrap();
    succeeds(&axon(root, "build"));
    binary_prints(root, "ok\n0");
    fs::write(root.join("src/helper.rs"), "pub fn show(s: String) -> i32 { 1 }").unwrap();
    assert!(!axon(root, "check").status.success());
}
