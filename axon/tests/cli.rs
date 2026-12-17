//! Axon CLI workflows in isolated projects.

use std::{fs, process::Command};

#[test]
fn new_preserves_edits_and_run_forwards_arguments() {
    let root = tempfile::tempdir().unwrap();
    let axon = env!("CARGO_BIN_EXE_axon");
    let create = || {
        Command::new(axon)
            .current_dir(root.path())
            .args(["new", "demo"])
            .output()
            .unwrap()
    };
    assert!(create().status.success());
    let project = root.path().join("demo");
    let config = project.join("synapse.toml");
    let entry = project.join("src/main.synapse");
    let modified = fs::read_to_string(&config).unwrap().replace("0.1.0", "1.2.3");
    let source = "function main(String city, String flag) -> String\n  returns city\n";
    fs::write(&config, &modified).unwrap();
    fs::write(&entry, source).unwrap();
    assert!(!create().status.success());
    assert_eq!(fs::read_to_string(config).unwrap(), modified);
    assert_eq!(fs::read_to_string(entry).unwrap(), source);
    for args in [
        vec!["run", "New York", "--verbose"],
        vec!["run", "--no-llm", "--", "New York", "--force"],
    ] {
        let result = Command::new(axon).current_dir(&project).args(args).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(result.stdout, b"New York\n");
    }
}
