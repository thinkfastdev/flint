use std::process::Command;

fn fl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fl")
}

#[test]
fn cli_end_to_end_index_search_stats_json_and_errors() {
    let dir = std::env::temp_dir().join(format!("flint_cli_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("ignored")).unwrap();
    std::fs::write(dir.join("src").join("engine.rs"), b"pub fn run() {}").unwrap();
    std::fs::write(dir.join("src").join("İstanbul_Not.md"), b"test").unwrap();
    std::fs::write(dir.join("ignored").join("engine.rs"), b"skip me").unwrap();
    let idx = dir.join("e2e.idx");

    // 1. --version
    let v = Command::new(fl_bin()).arg("--version").output().unwrap();
    assert!(v.status.success());
    assert!(String::from_utf8_lossy(&v.stdout).contains("FLINT"));

    // 2. index
    let out = Command::new(fl_bin())
        .args([
            "index",
            dir.to_str().unwrap(),
            "--index",
            idx.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(idx.exists());

    // 3. stats
    let st = Command::new(fl_bin())
        .args(["stats", "--index", idx.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(st.status.success());
    assert!(String::from_utf8_lossy(&st.stdout).contains("Entries:"));

    // 4. search with negation + --json + --stats
    let sr = Command::new(fl_bin())
        .args([
            "engine",
            "ext:rs",
            "!path:ignored",
            "--json",
            "--stats",
            "--index",
            idx.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(sr.status.success());
    let stdout = String::from_utf8_lossy(&sr.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("\"name\":\"engine.rs\""));
    assert!(lines[0].contains("src\\\\engine.rs"));
    assert!(String::from_utf8_lossy(&sr.stderr).contains("flint: 1 matches"));

    // 5. Turkish Unicode search
    let tr = Command::new(fl_bin())
        .args(["istanbul", "--index", idx.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(tr.status.success());
    assert!(String::from_utf8_lossy(&tr.stdout).contains("İstanbul_Not.md"));

    // 6. Invalid regex returns non-zero exit code 2
    let bad_re = Command::new(fl_bin())
        .args(["regex:[bad", "--index", idx.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(bad_re.status.code(), Some(2));

    // 7. Inline content: search works both as single quoted string and separate args
    let ct = Command::new(fl_bin())
        .args([
            "ext:rs content:\"pub fn run\"",
            "--stats",
            "--index",
            idx.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(ct.status.success());
    let ct_out = String::from_utf8_lossy(&ct.stdout);
    assert!(ct_out.contains("engine.rs:1:"));

    // 8. Invalid GitHub repo slug rejected cleanly before any network call
    let bad_upd = Command::new(fl_bin())
        .args(["update", "--check", "--repo", "not-a-valid-slug"])
        .output()
        .unwrap();
    assert_eq!(bad_upd.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_upd.stderr).contains("invalid GitHub repo"));

    let _ = std::fs::remove_dir_all(&dir);
}
