//! Minimal zero-dependency stdio MCP (Model Context Protocol) server for `fl mcp`.
//! Speaks JSON-RPC 2.0 over stdin/stdout (one JSON message per line) using the shared
//! strict recursive-descent JSON parser from `flint-updater`.

use std::io::{self, BufRead, Write};
use std::path::Path;

use flint_core::{FlintIndex, SearchOptions, SortField, SortOrder, search_content};
use flint_updater::json::{JsonValue, json_escape};

pub fn serve_mcp_stdio(index_path: &Path) -> i32 {
    let idx = match FlintIndex::open(index_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!(
                "fl mcp: cannot open {} ({e}). Run `fl index` first.",
                index_path.display()
            );
            return 1;
        }
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_jsonrpc_line(&idx, trimmed) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    0
}

/// Processes a single JSON-RPC 2.0 request line. Returns `None` for notifications.
pub fn handle_jsonrpc_line(idx: &FlintIndex, line: &str) -> Option<String> {
    let Ok(msg) = JsonValue::parse(line) else {
        return Some(
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}"
                .to_owned(),
        );
    };
    let method = msg.get_str("method").unwrap_or_default();
    let id_raw = msg.get("id").and_then(JsonValue::raw_number_or_quoted);

    // Notifications have no `id` and expect no response.
    if method.starts_with("notifications/") || id_raw.is_none() {
        return None;
    }
    let id_raw = id_raw.unwrap();

    let result_json = match method {
        "initialize" => format!(
            "{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"flint\",\"version\":\"{}\"}}}}",
            env!("CARGO_PKG_VERSION")
        ),
        "ping" => "{}".to_owned(),
        "tools/list" => concat!(
            "{\"tools\":[",
            "{\"name\":\"search_files\",\"description\":\"Search indexed Windows files and folders in milliseconds using FLINT syntax (ext:, path:, size:, dm:, !neg, |, regex:, ~fuzzy).\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"query\":{\"type\":\"string\"},\"limit\":{\"type\":\"integer\",\"default\":30},\"sort\":{\"type\":\"string\",\"enum\":[\"score\",\"name\",\"path\",\"size\",\"dm\"],\"default\":\"score\"},\"order\":{\"type\":\"string\",\"enum\":[\"asc\",\"desc\"]}},\"required\":[\"query\"]}},",
            "{\"name\":\"search_content\",\"description\":\"Search text inside files matched by a FLINT filename query.\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"file_query\":{\"type\":\"string\"},\"text\":{\"type\":\"string\"},\"limit\":{\"type\":\"integer\",\"default\":30}},\"required\":[\"file_query\",\"text\"]}}",
            "]}"
        )
        .to_owned(),
        "tools/call" => {
            let params = msg.get("params");
            let tool = params.and_then(|p| p.get_str("name")).unwrap_or_default();
            let args = params.and_then(|p| p.get("arguments"));
            match tool {
                "search_files" => {
                    let q = args
                        .and_then(|a| a.get_str("query"))
                        .unwrap_or_default();
                    let limit = args
                        .and_then(|a| a.get("limit"))
                        .and_then(JsonValue::as_u64)
                        .unwrap_or(30)
                        .clamp(1, 200) as usize;
                    let sort_by = match args
                        .and_then(|a| a.get_str("sort"))
                        .unwrap_or("score")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "name" => SortField::Name,
                        "path" => SortField::Path,
                        "size" => SortField::Size,
                        "dm" | "date" => SortField::DateModified,
                        _ => SortField::Score,
                    };
                    let sort_order = match args
                        .and_then(|a| a.get_str("order"))
                        .map(str::to_ascii_lowercase)
                        .as_deref()
                    {
                        Some("asc") => SortOrder::Asc,
                        Some("desc") => SortOrder::Desc,
                        _ => match sort_by {
                            SortField::Name | SortField::Path => SortOrder::Asc,
                            _ => SortOrder::Desc,
                        },
                    };
                    match idx.search(
                        q,
                        SearchOptions {
                            limit,
                            sort_by,
                            sort_order,
                            ..SearchOptions::default()
                        },
                    ) {
                        Ok(resp) => {
                            let mut text = String::new();
                            for h in &resp.hits {
                                text.push_str(&h.full_path);
                                text.push('\n');
                            }
                            if text.is_empty() {
                                text.push_str("No matching files.");
                            } else {
                                text.push_str(&format!(
                                    "\n({} matches in {:.2} ms)",
                                    resp.stats.total_matches,
                                    resp.stats.elapsed_us as f64 / 1000.0
                                ));
                            }
                            format!(
                                "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}",
                                json_escape(&text)
                            )
                        }
                        Err(e) => format!(
                            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}",
                            json_escape(&e)
                        ),
                    }
                }
                "search_content" => {
                    let fq = args
                        .and_then(|a| a.get_str("file_query"))
                        .unwrap_or_default();
                    let needle = args
                        .and_then(|a| a.get_str("text"))
                        .unwrap_or_default();
                    let limit = args
                        .and_then(|a| a.get("limit"))
                        .and_then(JsonValue::as_u64)
                        .unwrap_or(30)
                        .clamp(1, 200) as usize;
                    match idx.search(
                        fq,
                        SearchOptions {
                            limit: 5000,
                            auto_fuzzy_fallback: false,
                            ..SearchOptions::default()
                        },
                    ) {
                        Ok(resp) => {
                            let paths: Vec<String> = resp
                                .hits
                                .into_iter()
                                .filter(|h| !h.is_dir)
                                .map(|h| h.full_path)
                                .collect();
                            let hits = search_content(&paths, needle, limit);
                            let mut text = String::new();
                            for h in &hits {
                                text.push_str(&format!("{}:{}: {}\n", h.path, h.line_no, h.line_text));
                            }
                            if text.is_empty() {
                                text.push_str("No matching lines.");
                            }
                            format!(
                                "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}",
                                json_escape(&text)
                            )
                        }
                        Err(e) => format!(
                            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}",
                            json_escape(&e)
                        ),
                    }
                }
                other => {
                    return Some(format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
                        json_escape(&format!("unknown tool: {other}"))
                    ));
                }
            }
        }
        other => {
            return Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
                json_escape(&format!("method not found: {other}"))
            ));
        }
    };

    Some(format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"result\":{result_json}}}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::format::ROOT_PARENT;
    use flint_core::{IndexBuilder, RawEntry, VolumeMeta};

    #[test]
    fn mcp_initialize_list_sort_unicode_and_parse_error() {
        let dir = std::env::temp_dir().join(format!("flint_mcp_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("engine.rs");
        std::fs::write(&file, "pub fn needle_token() {}\n").unwrap();
        let file2 = dir.join("şirket.txt");
        std::fs::write(&file2, "hello").unwrap();

        let mut b = IndexBuilder::new();
        let v = b.add_volume(VolumeMeta::new("C:", b'C', true));
        let root = b.push_entry(RawEntry {
            parent: ROOT_PARENT,
            name: dir.to_string_lossy().into_owned(),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 0,
        });
        b.push_entry(RawEntry {
            parent: root,
            name: "engine.rs".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 24,
            mtime_secs: 0,
        });
        b.push_entry(RawEntry {
            parent: root,
            name: "şirket.txt".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 5,
            mtime_secs: 0,
        });
        let idx_path = dir.join("mcp.idx");
        b.build_to_file(&idx_path).unwrap();
        let idx = FlintIndex::open(&idx_path).unwrap();

        let init = handle_jsonrpc_line(
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .unwrap();
        assert!(init.contains("\"name\":\"flint\""));
        assert!(
            handle_jsonrpc_line(
                &idx,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .is_none()
        );

        let list =
            handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        assert!(
            list.contains("search_files")
                && list.contains("search_content")
                && list.contains("\"sort\"")
        );

        let sf = handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"engine.rs","sort":"size","order":"desc"}}}"#).unwrap();
        assert!(sf.contains("engine.rs"));

        let sc = handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_content","arguments":{"file_query":"engine.rs","text":"needle_token"}}}"#).unwrap();
        assert!(sc.contains("needle_token") && sc.contains(":1:"));

        let ping =
            handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#).unwrap();
        assert!(ping.contains("\"result\":{}"));

        // Escaped Turkish Unicode via standard Python json.dumps ensure_ascii=True
        let tr = handle_jsonrpc_line(
            &idx,
            r#"{"jsonrpc":"2.0","id":"tr-1","method":"tools/call","params":{"name":"search_files","arguments":{"query":"\u015firket"}}}"#,
        )
        .unwrap();
        assert!(tr.contains("\"id\":\"tr-1\"") && tr.contains("şirket.txt"));

        let bad = handle_jsonrpc_line(&idx, "{broken json").unwrap();
        assert!(bad.contains("-32700"));

        drop(idx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
