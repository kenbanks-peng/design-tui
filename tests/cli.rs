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
        vec!["--preview"],
        vec!["--preview", "--list"],
        vec!["fixture", "--preview", "--force"],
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

#[cfg(unix)]
#[test]
fn named_preview_opens_right_pane_without_installing_and_keeps_html_on_launch_failure() {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let root = cache.join("design-tui/v1");
    fs::create_dir_all(root.join("documents")).unwrap();
    fs::write(root.join("index.json"), serde_json::json!({
        "catalog": {"revision": "a".repeat(40), "designs": [{"slug": "fixture", "path": "design-md/fixture/DESIGN.md", "blob": "b".repeat(40)}]},
        "checked_at": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(), "etag": null
    }).to_string()).unwrap();
    fs::write(
        root.join(format!("documents/{}.md", "b".repeat(40))),
        "---\ncolors:\n  primary: '#aabbcc'\n---\n# Fixture",
    )
    .unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let browser = bin.join("terminal-browser");
    fs::write(
        &browser,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$LAUNCH_ARGS\"\nexit \"${LAUNCH_EXIT:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(&browser, fs::Permissions::from_mode(0o755)).unwrap();
    let launch_args = dir.path().join("launch-args");
    let run = |exit: &str| {
        Command::new(env!("CARGO_BIN_EXE_design"))
            .args(["fixture", "--preview"])
            .current_dir(dir.path())
            .env("XDG_CACHE_HOME", &cache)
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("PATH", &bin)
            .env("LAUNCH_ARGS", &launch_args)
            .env("LAUNCH_EXIT", exit)
            .output()
            .unwrap()
    };
    let output = run("0");
    assert!(output.status.success(), "{output:?}");
    assert!(!dir.path().join("DESIGN.md").exists());
    let html = dir.path().join("preview.html");
    assert!(
        fs::read_to_string(&html)
            .unwrap()
            .contains("--primary: #aabbcc")
    );
    assert_eq!(
        fs::read_to_string(&launch_args).unwrap(),
        format!(
            "open\n{}\n--split\nright\n",
            html.canonicalize().unwrap().display()
        )
    );
    assert!(!run("1").status.success());
    assert!(html.exists());
    fs::write(&html, "user page").unwrap();
    assert!(!run("0").status.success());
    assert_eq!(fs::read_to_string(html).unwrap(), "user page");
}
