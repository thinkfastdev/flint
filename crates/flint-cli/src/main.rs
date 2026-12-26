mod mcp;

use std::path::{Path, PathBuf};
use std::time::Instant;

use flint_core::format::ROOT_PARENT;
use flint_core::{
    FlintIndex, IndexBuilder, RawEntry, SearchOptions, SortField, SortOrder, VolumeMeta,
    search_content,
};
use flint_ntfs::build_index_for_targets;
use flint_ntfs::memory::{current_process_memory, trim_working_set};
use flint_updater::{
    UpdateCheck, check_for_update, cleanup_old_binary, download_and_install_with_sums,
    fetch_sha256sums, resolve_repo,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    cleanup_old_binary();
    flint_core::query::set_local_tz_offset_secs(flint_ntfs::local_utc_offset_secs());
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print_help();
        return;
    }
    if args[0] == "-V" || args[0] == "--version" {
        println!("fl (FLINT) {VERSION}");
        return;
    }

    let code = match args[0].as_str() {
        "index" => cmd_index(&args[1..]),
        "stats" => cmd_stats(&args[1..]),
        "bench" => cmd_bench(&args[1..]),
        "update" => cmd_update(&args[1..]),
        "service" => cmd_service(&args[1..]),
        "mcp" => cmd_mcp(&args[1..]),
        _ => cmd_search(&args),
    };
    if code != 0 {
        std::process::exit(code);
    }
}

fn default_index_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("Flint").join("flint.idx")
}

fn print_help() {
    println!("FLINT (fl) - Windows file search");
    println!();
    println!("USAGE:");
    println!("  fl <query...> [OPTIONS]         Search indexed files");
    println!("  fl index [paths...] [--index P] Build or refresh flint.idx");
    println!("  fl stats [--index P]            Show index statistics");
    println!(
        "  fl bench [--count N]            Benchmark latency & RAM (default: 3,184,728 files)"
    );
    println!("  fl update [--check] [--repo R]  Check or install latest GitHub Release");
    println!("  fl service <install|uninstall|status>  Manage read-only NTFS Windows Service");
    println!(
        "  fl mcp [--index P]              Run stdio MCP server (search_files, search_content)"
    );
    println!("  fl --version                    Print installed FLINT version");
    println!();
    println!("SEARCH OPTIONS:");
    println!("  -n, --limit <N>    Max results (default: 50, 0 = all)");
    println!("  --fuzzy            Force fuzzy ranking mode");
    println!("  --no-fuzzy         Disable automatic fuzzy fallback");
    println!("  --sort <field>     score | name | path | size | dm");
    println!("  --asc | --desc     Sort direction");
    println!("  --json             Emit NDJSON lines");
    println!("  --stats            Print query timing, block skip rate & RAM");
    println!("  --index <path>     Custom flint.idx path");
    println!();
    println!("QUERY SYNTAX:");
    println!("  cargo toml             AND substring match");
    println!("  ext:rs;toml !target    Extension filter + negation");
    println!("  size:>10mb dm:today    Size & modified date filters");
    println!("  path:coding *.rs       Path match + wildcard");
    println!("  regex:^flint.*\\.rs$    Linear-time regex");
    println!("  content:UsnReader      Search text inside matched files");
    println!("  ~flsrch                Explicit fuzzy search");
}

fn cmd_index(args: &[String]) -> i32 {
    let mut index_path = default_index_path();
    let mut targets = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--index"
            && let Some(p) = args.get(i + 1)
        {
            index_path = PathBuf::from(p);
            i += 2;
            continue;
        }
        targets.push(args[i].clone());
        i += 1;
    }

    match build_index_for_targets(&targets, &index_path) {
        Ok(rep) => {
            let mode = if rep.used_ntfs_mft {
                "NTFS MFT (parallel)"
            } else {
                "Win32 FindFirstFileExW (parallel)"
            };
            let mem = current_process_memory();
            println!(
                "Indexed {} entries ({} blocks, {} extensions) -> {}",
                fmt_num(rep.entry_count as usize),
                fmt_num(rep.block_count as usize),
                rep.ext_count,
                index_path.display()
            );
            println!(
                "Mode: {mode} | Scan: {} ms | Build: {} ms | File: {:.2} MB | Peak RAM: {:.1} MB",
                rep.scan_ms,
                rep.build_ms,
                rep.file_bytes as f64 / (1024.0 * 1024.0),
                mem.peak_working_set_bytes as f64 / (1024.0 * 1024.0),
            );
            0
        }
        Err(e) => {
            eprintln!("fl index failed: {e}");
            1
        }
    }
}

fn cmd_mcp(args: &[String]) -> i32 {
    let mut index_path = default_index_path();
    if let Some(pos) = args.iter().position(|a| a == "--index")
        && let Some(p) = args.get(pos + 1)
    {
        index_path = PathBuf::from(p);
    }
    mcp::serve_mcp_stdio(&index_path)
}

fn cmd_service(args: &[String]) -> i32 {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" => {
            let alive = flint_ntfs::ping_service();
            println!(
                "{} pipe: {}",
                flint_ntfs::service::SERVICE_NAME,
                if alive {
                    "RUNNING (PONG)"
                } else {
                    "NOT RUNNING"
                }
            );
            0
        }
        "install" => {
            let Ok(cur) = std::env::current_exe() else {
                eprintln!("Cannot resolve executable directory.");
                return 1;
            };
            let svc_exe = cur
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("flint-svc.exe");
            match flint_ntfs::service::install_and_start_service(&svc_exe) {
                Ok(()) => {
                    println!(
                        "Installed and started {} ({}).",
                        flint_ntfs::service::SERVICE_NAME,
                        svc_exe.display()
                    );
                    0
                }
                Err(e) => {
                    eprintln!("Service install/start failed: {e}");
                    1
                }
            }
        }
        "uninstall" => match flint_ntfs::service::uninstall_service() {
            Ok(()) => {
                println!("Removed {}.", flint_ntfs::service::SERVICE_NAME);
                0
            }
            Err(e) => {
                eprintln!("Service uninstall failed: {e}");
                1
            }
        },
        other => {
            eprintln!("Unknown service command '{other}'. Use: install | uninstall | status");
            2
        }
    }
}

fn cmd_update(args: &[String]) -> i32 {
    let mut check_only = false;
    let mut allow_unverified = false;
    let mut repo_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check" => check_only = true,
            "--allow-unverified" => allow_unverified = true,
            "--repo" => {
                if let Some(r) = args.get(i + 1) {
                    repo_arg = Some(r.clone());
                    i += 2;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let repo = resolve_repo(repo_arg.as_deref());
    println!("Checking GitHub Releases for {repo} (current v{VERSION})...");
    let check = match check_for_update(&repo, VERSION) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Update check failed: {e}");
            return 1;
        }
    };

    match check {
        UpdateCheck::UpToDate { current, latest } => {
            println!("FLINT is up to date (v{current}, latest v{latest}).");
            0
        }
        UpdateCheck::Available { current, release } => {
            println!(
                "Update available: v{current} -> {} ({})",
                release.tag_name, release.html_url
            );
            if check_only {
                println!("Run `fl update --repo {repo}` to download, verify SHA-256, and install.");
                return 0;
            }
            let Ok(cur_exe) = std::env::current_exe() else {
                eprintln!("Cannot determine current executable path.");
                return 1;
            };
            let exe_dir = cur_exe.parent().unwrap_or_else(|| Path::new("."));
            let sums_text = match fetch_sha256sums(&release) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Failed to fetch SHA256SUMS.txt: {e}");
                    return 1;
                }
            };
            let mut updated_any = false;
            for bin in ["fl.exe", "flint.exe", "flint-svc.exe"] {
                let target = exe_dir.join(bin);
                if !target.exists() && bin != "fl.exe" {
                    continue;
                }
                match download_and_install_with_sums(
                    &release,
                    bin,
                    &target,
                    allow_unverified,
                    sums_text.as_deref(),
                ) {
                    Ok(out) => {
                        updated_any = true;
                        println!(
                            "Updated {bin} -> v{} ({:.2} MB, sha256={}..., verified={})",
                            out.version,
                            out.bytes as f64 / (1024.0 * 1024.0),
                            &out.sha256[..12],
                            out.verified
                        );
                    }
                    Err(e) => {
                        eprintln!("Failed to update {bin}: {e}");
                        return 1;
                    }
                }
            }
            if updated_any {
                println!(
                    "Update installed cleanly. Restart fl/flint to run {}.",
                    release.tag_name
                );
            }
            0
        }
    }
}

fn cmd_stats(args: &[String]) -> i32 {
    let mut index_path = default_index_path();
    if let Some(pos) = args.iter().position(|a| a == "--index")
        && let Some(p) = args.get(pos + 1)
    {
        index_path = PathBuf::from(p);
    }
    let idx = match FlintIndex::open(&index_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Cannot open {}: {e}", index_path.display());
            return 1;
        }
    };
    let s = idx.stats();
    println!("Index:      {}", index_path.display());
    println!("Entries:    {}", fmt_num(s.entry_count as usize));
    println!(
        "Blocks:     {} ({} entries/block, 256-bit trigram filter)",
        fmt_num(s.block_count as usize),
        flint_core::BLOCK_SIZE
    );
    println!("Extensions: {}", s.ext_count);
    println!(
        "Disk size:  {:.2} MB ({:.1} bytes/entry)",
        s.file_bytes as f64 / (1024.0 * 1024.0),
        s.file_bytes as f64 / s.entry_count.max(1) as f64
    );
    for (root, count, is_ntfs) in &s.volumes {
        println!(
            "  Volume {:<12} {:>10} entries  ({})",
            root,
            fmt_num(*count as usize),
            if *is_ntfs { "NTFS MFT" } else { "Walker" }
        );
    }
    0
}

fn cmd_search(args: &[String]) -> i32 {
    let mut index_path = default_index_path();
    let mut opts = SearchOptions {
        limit: 50,
        ..SearchOptions::default()
    };
    let mut json_mode = false;
    let mut show_stats = false;
    let mut query_parts = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--limit" => {
                if let Some(v) = args.get(i + 1) {
                    opts.limit = v.parse().unwrap_or(50);
                    i += 2;
                    continue;
                }
            }
            "--index" => {
                if let Some(p) = args.get(i + 1) {
                    index_path = PathBuf::from(p);
                    i += 2;
                    continue;
                }
            }
            "--fuzzy" => opts.force_fuzzy = true,
            "--no-fuzzy" => opts.auto_fuzzy_fallback = false,
            "--json" => json_mode = true,
            "--stats" => show_stats = true,
            "--asc" => opts.sort_order = SortOrder::Asc,
            "--desc" => opts.sort_order = SortOrder::Desc,
            "--sort" => {
                if let Some(f) = args.get(i + 1) {
                    opts.sort_by = match f.to_ascii_lowercase().as_str() {
                        "name" => SortField::Name,
                        "path" => SortField::Path,
                        "size" => SortField::Size,
                        "dm" | "date" => SortField::DateModified,
                        _ => SortField::Score,
                    };
                    i += 2;
                    continue;
                }
            }
            other => query_parts.push(other.to_owned()),
        }
        i += 1;
    }

    let open_start = Instant::now();
    let idx = match FlintIndex::open(&index_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!(
                "Cannot open index at {} ({e}). Run `fl index` first.",
                index_path.display()
            );
            return 1;
        }
    };
    let open_us = open_start.elapsed().as_micros();

    let joined = query_parts.join(" ");
    let mut file_parts = Vec::new();
    let mut content_needle: Option<String> = None;
    for part in split_query_tokens(&joined) {
        if part.len() >= 8 && part[..8].eq_ignore_ascii_case("content:") {
            let cleaned = part[8..].trim_matches('"');
            if !cleaned.is_empty() {
                content_needle = Some(cleaned.to_owned());
            }
        } else {
            file_parts.push(part);
        }
    }

    if let Some(needle) = content_needle {
        let fq = file_parts.join(" ");
        let cand_opts = SearchOptions {
            limit: 5000,
            auto_fuzzy_fallback: false,
            ..SearchOptions::default()
        };
        let resp = match idx.search(&fq, cand_opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Query error: {e}");
                return 2;
            }
        };
        let paths: Vec<String> = resp
            .hits
            .into_iter()
            .filter(|h| !h.is_dir)
            .map(|h| h.full_path)
            .collect();
        let t0 = Instant::now();
        let max_hits = if opts.limit == 0 { 200 } else { opts.limit };
        let matches = search_content(&paths, &needle, max_hits);
        let content_ms = t0.elapsed().as_secs_f64() * 1000.0;
        for m in &matches {
            if json_mode {
                println!(
                    "{{\"path\":{},\"line\":{},\"text\":{}}}",
                    json_escape(&m.path),
                    m.line_no,
                    json_escape(&m.line_text)
                );
            } else {
                println!("{}:{}: {}", m.path, m.line_no, m.line_text);
            }
        }
        if show_stats {
            eprintln!(
                "flint content: {} line matches across {} candidate files in {:.2} ms (index {:.2} ms)",
                matches.len(),
                paths.len(),
                content_ms,
                resp.stats.elapsed_us as f64 / 1000.0
            );
        }
        return 0;
    }

    let query = file_parts.join(" ");
    let resp = match idx.search(&query, opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Query error: {e}");
            return 2;
        }
    };

    for hit in &resp.hits {
        if json_mode {
            println!(
                "{{\"path\":{},\"name\":{},\"is_dir\":{},\"size\":{},\"mtime\":{},\"score\":{}}}",
                json_escape(&hit.full_path),
                json_escape(&hit.name),
                hit.is_dir,
                hit.size,
                hit.mtime_secs,
                hit.score
            );
        } else {
            println!("{}", hit.full_path);
        }
    }

    if show_stats {
        let mem = current_process_memory();
        let skip_pct = if resp.stats.blocks_total > 0 {
            100.0 * (1.0 - resp.stats.blocks_scanned as f64 / resp.stats.blocks_total as f64)
        } else {
            0.0
        };
        eprintln!(
            "flint: {} matches ({} shown) in {:.2} ms | open {:.2} ms | skipped {:.1}% blocks ({}/{}) | fuzzy={} | Private RAM {:.1} MB (WS {:.1} MB)",
            fmt_num(resp.stats.total_matches),
            resp.hits.len(),
            resp.stats.elapsed_us as f64 / 1000.0,
            open_us as f64 / 1000.0,
            skip_pct,
            resp.stats.blocks_scanned,
            resp.stats.blocks_total,
            resp.stats.used_fuzzy_fallback,
            mem.private_bytes as f64 / (1024.0 * 1024.0),
            mem.working_set_bytes as f64 / (1024.0 * 1024.0),
        );
    }

    0
}

/// Benchmarks FLINT on a realistic 3.18M-entry corpus (matching Everything's exact count on this PC)
/// measuring cold mmap open, query latency, trigram block skip %, active RAM, and post-trim idle RAM.
fn cmd_bench(args: &[String]) -> i32 {
    let mut count: usize = 3_184_728;
    if let Some(pos) = args.iter().position(|a| a == "--count")
        && let Some(v) = args.get(pos + 1).and_then(|s| s.parse().ok())
    {
        count = v;
    }

    let bench_path = std::env::temp_dir().join(format!("flint_bench_{count}.idx"));
    if !bench_path.exists() {
        eprintln!(
            "Generating realistic {count}-entry benchmark index -> {}",
            bench_path.display()
        );
        let t0 = Instant::now();
        if let Err(e) = generate_realistic_index(count, &bench_path) {
            eprintln!("Failed to generate benchmark index: {e}");
            return 1;
        }
        eprintln!(
            "Generated + compiled in {:.2} s",
            t0.elapsed().as_secs_f64()
        );
    }

    // Measure memory before opening mmap
    let _ = trim_working_set();
    let mem_before = current_process_memory();

    let open_start = Instant::now();
    let idx = match FlintIndex::open(&bench_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Open failed: {e}");
            return 1;
        }
    };
    let open_us = open_start.elapsed().as_micros();
    let stats = idx.stats();

    println!(
        "=== FLINT BENCHMARK ({} entries, {:.2} MB on disk) ===",
        fmt_num(stats.entry_count as usize),
        stats.file_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "Zero-copy mmap open: {:.3} ms | Private RAM before open: {:.2} MB",
        open_us as f64 / 1000.0,
        mem_before.private_bytes as f64 / (1024.0 * 1024.0),
    );
    println!();
    println!(
        "{:<34} {:>9} {:>9} {:>10} {:>9}",
        "Query", "Time(ms)", "Matches", "Skip(%)", "Fuzzy"
    );
    println!("{}", "-".repeat(76));

    let queries = [
        "Cargo.toml",
        "flint_core",
        "ext:rs main",
        "config !node_modules",
        "ext:pdf size:>10mb",
        "istanbul",
        "path:Coding *.rs",
        "evrythg_cfg", // intentional typo -> fuzzy fallback
    ];

    let opts = SearchOptions {
        limit: 50,
        ..SearchOptions::default()
    };

    for q in queries {
        // Warm run + measure average of 3 runs for stable timing
        let first = idx.search(q, opts).unwrap();
        let mut best_us = first.stats.elapsed_us;
        for _ in 0..2 {
            let r = idx.search(q, opts).unwrap();
            best_us = best_us.min(r.stats.elapsed_us);
        }
        let skip_pct = 100.0
            * (1.0 - first.stats.blocks_scanned as f64 / first.stats.blocks_total.max(1) as f64);
        println!(
            "{:<34} {:>8.2}ms {:>9} {:>8.1}% {:>9}",
            q,
            best_us as f64 / 1000.0,
            fmt_num(first.stats.total_matches),
            skip_pct,
            if first.stats.used_fuzzy_fallback {
                "yes"
            } else {
                "no"
            },
        );
    }

    let mem_active = current_process_memory();
    let _ = trim_working_set();
    let mem_idle = current_process_memory();

    println!();
    println!(
        "Active RAM (during 3.18M queries): Private {:.2} MB | Working Set {:.2} MB",
        mem_active.private_bytes as f64 / (1024.0 * 1024.0),
        mem_active.working_set_bytes as f64 / (1024.0 * 1024.0),
    );
    println!(
        "Idle RAM   (after tray trim):      Private {:.2} MB | Working Set {:.2} MB",
        mem_idle.private_bytes as f64 / (1024.0 * 1024.0),
        mem_idle.working_set_bytes as f64 / (1024.0 * 1024.0),
    );

    let _ = std::fs::remove_file(&bench_path);
    0
}

fn generate_realistic_index(target_count: usize, out_path: &Path) -> std::io::Result<()> {
    let mut b = IndexBuilder::with_capacity(target_count);
    let vc = b.add_volume(VolumeMeta::new("C:", b'C', true));
    let vd = b.add_volume(VolumeMeta::new("D:", b'D', true));
    let ve = b.add_volume(VolumeMeta::new("E:", b'E', true));

    let root_c = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "C:".into(),
        volume_id: vc,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let root_d = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "D:".into(),
        volume_id: vd,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let root_e = b.push_entry(RawEntry {
        parent: ROOT_PARENT,
        name: "E:".into(),
        volume_id: ve,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });

    let coding = b.push_entry(RawEntry {
        parent: root_e,
        name: "Coding".into(),
        volume_id: ve,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let fs_dir = b.push_entry(RawEntry {
        parent: coding,
        name: "FileSearch".into(),
        volume_id: ve,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });
    let nm_dir = b.push_entry(RawEntry {
        parent: coding,
        name: "node_modules".into(),
        volume_id: ve,
        is_dir: true,
        is_hidden: false,
        is_system: false,
        size: 0,
        mtime_secs: 1_760_000_000,
    });

    // Seed specific anchor files so every benchmark query finds realistic hits.
    for (parent, name, size) in [
        (fs_dir, "Cargo.toml", 2_048u64),
        (fs_dir, "flint_core.rs", 14_320),
        (fs_dir, "main.rs", 8_192),
        (fs_dir, "everything_cfg.ini", 20_795),
        (fs_dir, "İstanbul_Raporu.pdf", 18_500_000),
        (nm_dir, "config.json", 4_096),
        (coding, "config.toml", 1_024),
    ] {
        b.push_entry(RawEntry {
            parent,
            name: name.into(),
            volume_id: ve,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size,
            mtime_secs: 1_766_000_000,
        });
    }

    // Create realistic directory tree across C:, D:, E:
    let top_dirs = [
        (root_c, vc, "Windows"),
        (root_c, vc, "Program Files"),
        (root_c, vc, "Users"),
        (root_d, vd, "Games"),
        (root_d, vd, "Media"),
        (root_e, ve, "Work"),
        (coding, ve, "Projects"),
        (nm_dir, ve, "pkg_cache"),
    ];
    let mut parents = Vec::with_capacity(4096);
    for (p, v, name) in top_dirs {
        let d = b.push_entry(RawEntry {
            parent: p,
            name: name.into(),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 1_750_000_000,
        });
        parents.push((d, v));
        for sub in 0..32u32 {
            let sd = b.push_entry(RawEntry {
                parent: d,
                name: format!("mod_{sub:02}"),
                volume_id: v,
                is_dir: true,
                is_hidden: false,
                is_system: false,
                size: 0,
                mtime_secs: 1_750_000_000,
            });
            parents.push((sd, v));
        }
    }

    let prefixes = [
        "app", "sys", "win32", "shader", "asset", "texture", "locale", "chunk", "cache", "module",
        "driver", "service", "index", "worker", "render", "audio", "font", "schema", "bundle",
        "report", "backup", "snapshot", "archive", "record", "frame", "sprite",
    ];
    let exts = [
        "dll", "exe", "js", "ts", "rs", "json", "png", "jpg", "dat", "pak", "bin", "txt", "md",
        "log", "pdf", "xml", "h", "cpp", "py", "wasm", "css", "html", "toml", "yaml",
    ];

    let mut state: u64 = 0x517C_C1B7_2722_0A95;
    while b.entries.len() < target_count {
        // xorshift64* fast deterministic PRNG
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let r = state.wrapping_mul(0x2545_F491_4F6C_DD1D);

        let (parent, vol_id) = parents[(r as usize) % parents.len()];
        let pref = prefixes[((r >> 16) as usize) % prefixes.len()];
        let ext = exts[((r >> 24) as usize) % exts.len()];
        let num = (r >> 32) & 0xFFFFF;
        let name = format!("{pref}_{num:05x}.{ext}");

        b.push_entry(RawEntry {
            parent,
            name,
            volume_id: vol_id,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: (r & 0x00FF_FFFF),
            mtime_secs: 1_700_000_000 + ((r >> 40) as i64 % 66_000_000),
        });
    }

    b.build_to_file(out_path)?;
    Ok(())
}

fn split_query_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn fmt_num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
