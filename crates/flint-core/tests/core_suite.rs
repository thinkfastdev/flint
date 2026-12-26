use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use flint_core::format::{BlockFilter, ROOT_PARENT};
use flint_core::{
    DeltaEntry, FlintIndex, IndexBuilder, RawEntry, SearchOptions, SortField, SortOrder,
    VolumeMeta, parse_query,
};

fn unique_tmp_idx(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "flint_suite_{tag}_{}_{}.idx",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn build_rich_fixture(tag: &str) -> (FlintIndex, PathBuf) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let start_of_today_utc = now - now.rem_euclid(86_400);
    let today_sample = start_of_today_utc + 60;

    let mut b = IndexBuilder::new();
    let v = b.add_volume(VolumeMeta::new("E:", b'E', true));
    let root = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "E:".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: now,
    });
    let prog = b.push_entry(RawEntry {
        parent: root,
        name: "Program Files".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: now,
    });
    let src = b.push_entry(RawEntry {
        parent: root,
        name: "src".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: now,
    });
    let fp = b.push_entry(RawEntry {
        parent: root,
        name: ".fingerprint".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: now,
    });

    let items = [
        (src, "flint.rs", 4_096u64, today_sample),
        (fp, "flint.rs", 4_096, today_sample),
        (src, "README.md", 0, start_of_today_utc - 86_400 * 2),
        (src, "readme.txt", 250_000, start_of_today_utc - 86_400 * 10),
        (prog, "App Launcher.exe", 20_000_000, today_sample),
        (src, "İstanbul_Şifre_Çalışma.pdf", 2_000_000, today_sample),
        (src, "straße_über.toml", 512, today_sample),
    ];
    for (parent, name, size, mtime) in items {
        b.push_entry(RawEntry {
            parent,
            name: name.into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size,
            mtime_secs: mtime,
        });
    }

    let path = unique_tmp_idx(tag);
    b.build_to_file(&path).unwrap();
    let idx = FlintIndex::open(&path).unwrap();
    (idx, path)
}

#[test]
fn query_operators_or_not_quotes_case_regex_size_date() {
    let (idx, path) = build_rich_fixture("ops");
    let opts = SearchOptions::default();

    // OR + extension
    let r = idx.search("ext:rs | ext:toml", opts).unwrap();
    assert_eq!(r.hits.len(), 3);

    // Quoted phrase with space
    let r = idx.search("\"App Launcher\"", opts).unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].name, "App Launcher.exe");

    // Case-sensitive match
    let r = idx.search("case:README", opts).unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].name, "README.md");

    // Regex match
    let r = idx.search(r"regex:^flint\.(rs|toml)$", opts).unwrap();
    assert_eq!(r.hits.len(), 2);

    // Size filters: empty & range
    let r = idx.search("file: size:empty", opts).unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].name, "README.md");

    let r = idx.search("size:100kb..500kb", opts).unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].name, "readme.txt");

    // Date modified: today
    let r = idx.search("file: dm:today ext:rs", opts).unwrap();
    assert_eq!(r.hits.len(), 2);

    // Path relevance: `src\flint.rs` ranks ABOVE `.fingerprint\flint.rs`!
    let r = idx.search("flint.rs", opts).unwrap();
    assert_eq!(r.hits.len(), 2);
    assert!(r.hits[0].full_path.contains(r"\src\"));
    assert!(r.hits[1].full_path.contains(r"\.fingerprint\"));

    // Turkish & German Unicode search
    let r = idx.search("istanbul şifre", opts).unwrap();
    assert_eq!(r.hits.len(), 1);
    let r = idx.search("straße", opts).unwrap();
    assert_eq!(r.hits.len(), 1);

    // Invalid syntax produces explicit errors, never panics
    assert!(parse_query("regex:[unclosed").is_err());
    assert!(parse_query("size:notanumber").is_err());
    assert!(parse_query("size:NaN").is_err());
    assert!(parse_query("size:inf").is_err());
    assert!(parse_query("size:-10").is_err());
    assert!(parse_query("dm:2026-02-31").is_err());
    assert!(parse_query("dm:2026-04-31").is_err());
    assert!(parse_query("dm:2026-01-01..2026-06-30").is_ok());

    // Local timezone offset test: UTC+3 (Istanbul) at 2026-12-25 22:30 UTC == 2026-12-26 01:30 TRT.
    // Start of local "today" must be 2026-12-25 21:00 UTC (= 1_766_696_400).
    let now_utc = 1_766_701_800i64; // 2026-12-25 22:30:00 UTC
    let q_trt = flint_core::query::parse_query_with_tz("dm:today", now_utc, 10_800).unwrap();
    if let flint_core::query::TermKind::DateModifiedRange { min_secs, .. } =
        &q_trt.groups[0].terms[0].kind
    {
        assert_eq!(*min_secs, Some(1_766_696_400));
    } else {
        panic!("expected DateModifiedRange");
    }
    assert!(parse_query("dm:2026-99-99").is_err());

    drop(idx);
    let _ = std::fs::remove_file(path);
}

#[test]
fn sorting_and_delta_overlay_work_together() {
    let (mut idx, path) = build_rich_fixture("sort_delta");

    // Sort by size descending -> App Launcher.exe (20MB) first
    let r = idx
        .search(
            "file:",
            SearchOptions {
                sort_by: SortField::Size,
                sort_order: SortOrder::Desc,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(r.hits[0].name, "App Launcher.exe");

    // Delete `App Launcher.exe` via live delta overlay & add a brand-new live file
    let del_idx = r.hits[0].entry_idx.unwrap();
    idx.delta.record_delete(del_idx);
    idx.delta.record_add(DeltaEntry {
        full_path: r"E:\src\fresh_live_file.rs".into(),
        name: "fresh_live_file.rs".into(),
        ext_lower: "rs".into(),
        is_dir: false,
        size: 128,
        mtime_secs: 1_766_700_000,
    });

    let r_del = idx
        .search(
            "\"App Launcher\"",
            SearchOptions {
                auto_fuzzy_fallback: false,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert!(r_del.hits.is_empty());

    let r_add = idx
        .search("fresh_live_file", SearchOptions::default())
        .unwrap();
    assert_eq!(r_add.hits.len(), 1);
    assert_eq!(r_add.hits[0].name, "fresh_live_file.rs");

    // Path-based deletion (used by live USN Journal events)
    idx.delta.record_delete_path(r"E:\src\fresh_live_file.rs");
    let r_gone = idx
        .search(
            "fresh_live_file",
            SearchOptions {
                auto_fuzzy_fallback: false,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert!(r_gone.hits.is_empty());

    drop(idx);
    let _ = std::fs::remove_file(path);
}

#[test]
fn real_project_file_outranks_hundreds_of_cargo_registry_copies() {
    let mut b = IndexBuilder::new();
    let v = b.add_volume(VolumeMeta::new("C:", b'C', true));
    let root = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "C:".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let cargo_reg = b.push_entry(RawEntry {
        parent: root,
        name: ".cargo".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let reg = b.push_entry(RawEntry {
        parent: cargo_reg,
        name: "registry".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let src_dir = b.push_entry(RawEntry {
        parent: reg,
        name: "src".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    for i in 0..300u32 {
        let crate_dir = b.push_entry(RawEntry {
            parent: src_dir,
            name: format!("dep_{i:03}"),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 1_760_000_000,
        });
        b.push_entry(RawEntry {
            parent: crate_dir,
            name: "Cargo.toml".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 1024,
            mtime_secs: 1_760_000_000,
        });
    }
    let proj = b.push_entry(RawEntry {
        parent: root,
        name: "MyProject".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    b.push_entry(RawEntry {
        parent: proj,
        name: "Cargo.toml".into(),
        volume_id: v,
        is_dir: false,
        is_hidden: false,
        is_system: false,
        size: 1024,
        mtime_secs: 1_760_000_000,
    });

    let p = unique_tmp_idx("cargo_rank");
    b.build_to_file(&p).unwrap();
    let idx = FlintIndex::open(&p).unwrap();
    let res = idx
        .search(
            "Cargo.toml",
            SearchOptions {
                limit: 5,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(res.hits[0].full_path, r"C:\MyProject\Cargo.toml");

    drop(idx);
    let _ = std::fs::remove_file(p);
}

#[test]
fn path_bitset_includes_intermediate_subdirectories() {
    let mut b = IndexBuilder::new();
    let v = b.add_volume(VolumeMeta::new("E:", b'E', true));
    let root = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "E:".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let fs = b.push_entry(RawEntry {
        parent: root,
        name: "FileSearch".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let crates = b.push_entry(RawEntry {
        parent: fs,
        name: "crates".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let core = b.push_entry(RawEntry {
        parent: crates,
        name: "flint-core".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let src = b.push_entry(RawEntry {
        parent: core,
        name: "src".into(),
        volume_id: v,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    b.push_entry(RawEntry {
        parent: src,
        name: "lib.rs".into(),
        volume_id: v,
        is_dir: false,
        is_hidden: false,
        is_system: false,
        size: 100,
        mtime_secs: 1_760_000_000,
    });

    let p = unique_tmp_idx("path_subdirs");
    b.build_to_file(&p).unwrap();
    let idx = FlintIndex::open(&p).unwrap();
    let res = idx
        .search(
            r"path:FileSearch\crates",
            SearchOptions {
                limit: 0,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    let paths: Vec<&str> = res.hits.iter().map(|h| h.full_path.as_str()).collect();
    // Should include crates, flint-core, src, AND lib.rs (4 total!)
    assert_eq!(paths.len(), 4, "got: {paths:?}");
    assert!(paths.contains(&r"E:\FileSearch\crates\flint-core"));
    assert!(paths.contains(&r"E:\FileSearch\crates\flint-core\src"));

    drop(idx);
    let _ = std::fs::remove_file(p);
}

#[test]
fn corrupt_and_truncated_index_files_are_rejected_cleanly() {
    let p = unique_tmp_idx("corrupt");

    // Truncated
    std::fs::write(&p, b"FLINT").unwrap();
    assert!(FlintIndex::open(&p).is_err());

    // Wrong magic
    let mut bad = vec![0u8; 256];
    bad[..8].copy_from_slice(b"NOTFLINT");
    std::fs::write(&p, &bad).unwrap();
    assert!(FlintIndex::open(&p).is_err());

    // Wrong version
    bad[..8].copy_from_slice(b"FLINTIDX");
    bad[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&p, &bad).unwrap();
    assert!(FlintIndex::open(&p).is_err());

    let _ = std::fs::remove_file(p);
}

#[test]
fn block_filter_has_zero_false_negatives() {
    let names = [
        "Cargo.toml",
        "flint_core.rs",
        "WindowsUpdate.log",
        "my-super-file_2026.json",
        "a.b",
    ];
    let mut block = BlockFilter::empty();
    for n in names {
        block.insert_name_bytes(n.as_bytes());
    }
    for n in names {
        let lower = n.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        if bytes.len() >= 3 {
            for len in 3..=bytes.len() {
                for start in 0..=(bytes.len() - len) {
                    let mask = BlockFilter::from_query_bytes(&bytes[start..start + len]);
                    assert!(
                        block.contains_all(&mask),
                        "false negative for substring {:?} of {:?}",
                        &lower[start..start + len],
                        n
                    );
                }
            }
        }
    }
}
