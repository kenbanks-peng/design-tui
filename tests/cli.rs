use std::process::{Command, Stdio};

#[test]
fn help_and_version_work_without_network() {
    for arg in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_design"))
            .arg(arg)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("design"));
    }
}

#[test]
fn picker_requires_terminal_and_does_not_write_files() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_design"))
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interactive terminal"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn rejects_ambiguous_or_unsafe_cli_combinations() {
    for args in [
        vec!["--force"],
        vec!["--list", "anthropic"],
        vec!["--list", "--force"],
        vec!["--not-an-option"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_design"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "arguments should be rejected: {:?}",
            output
        );
    }
}

#[test]
fn list_uses_xdg_cache_override_without_network() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("design-tui/v1");
    std::fs::create_dir_all(&root).unwrap();
    let index = serde_json::json!({
        "catalog": {
            "revision": "a".repeat(40),
            "designs": [{"slug": "xdg-fixture", "path": "design-md/xdg-fixture/DESIGN.md", "blob": "b".repeat(40)}]
        },
        "checked_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
        "etag": null
    });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_design"))
        .arg("--list")
        .env("XDG_CACHE_HOME", dir.path())
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "xdg-fixture\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("cached"));
}

#[test]
fn named_install_writes_uppercase_filename_and_protects_existing_file() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let root = cache.join("design-tui/v1");
    std::fs::create_dir_all(root.join("documents")).unwrap();
    let blob = "b".repeat(40);
    let index = serde_json::json!({
        "catalog": {
            "revision": "a".repeat(40),
            "designs": [{"slug": "fixture", "path": "design-md/fixture/DESIGN.md", "blob": blob}]
        },
        "checked_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
        "etag": null
    });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();
    let contents = "# Design\r\nlicense: keep me\n";
    std::fs::write(root.join(format!("documents/{blob}.md")), contents).unwrap();
    let install = |force: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_design"));
        command
            .arg("fixture")
            .current_dir(dir.path())
            .env("XDG_CACHE_HOME", &cache)
            .env("HTTPS_PROXY", "http://127.0.0.1:9");
        if force {
            command.arg("--force");
        }
        command.output().unwrap()
    };
    let output = install(false);
    assert!(output.status.success(), "{:?}", output);
    let filenames = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert!(filenames.contains(&std::ffi::OsString::from("DESIGN.md")));
    assert!(!filenames.contains(&std::ffi::OsString::from("design.md")));
    assert_eq!(
        std::fs::read(dir.path().join("DESIGN.md")).unwrap(),
        contents.as_bytes()
    );
    std::fs::write(dir.path().join("DESIGN.md"), "existing").unwrap();
    let rejected = install(false);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("DESIGN.md already exists"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("DESIGN.md")).unwrap(),
        "existing"
    );
    assert!(install(true).status.success());
    assert_eq!(
        std::fs::read(dir.path().join("DESIGN.md")).unwrap(),
        contents.as_bytes()
    );
}
