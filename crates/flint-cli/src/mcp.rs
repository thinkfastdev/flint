//! Minimal zero-dependency stdio MCP (Model Context Protocol) server for `fl mcp`.
//! Speaks JSON-RPC 2.0 over stdin/stdout (one JSON message per line).
//! Exposes `search_files` and `search_content` over the memory-mapped `flint.idx`.

use std::io::{self, BufRead, Write};
use std::path::Path;

use flint_core::{FlintIndex, SearchOptions, search_content};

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
    let method = extract_json_str(line, "method").unwrap_or_default();
    let id = extract_json_id(line);

    // Notifications have no `id` and expect no response.
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id_raw = id.unwrap();

    let result_json = match method.as_str() {
        "initialize" => format!(
            "{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"flint\",\"version\":\"{}\"}}}}",
            env!("CARGO_PKG_VERSION")
        ),
        "ping" => "{}".to_owned(),
        "tools/list" => concat!(
            "{\"tools\":[",
            "{\"name\":\"search_files\",\"description\":\"Search indexed Windows files and folders in milliseconds using FLINT syntax (ext:, path:, size:, dm:, !neg, |, regex:, ~fuzzy).\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"query\":{\"type\":\"string\"},\"limit\":{\"type\":\"integer\",\"default\":30}},\"required\":[\"query\"]}},",
            "{\"name\":\"search_content\",\"description\":\"Search text inside files matched by a FLINT filename query.\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"file_query\":{\"type\":\"string\"},\"text\":{\"type\":\"string\"},\"limit\":{\"type\":\"integer\",\"default\":30}},\"required\":[\"file_query\",\"text\"]}}",
            "]}"
        )
        .to_owned(),
        "tools/call" => {
            let tool = extract_json_str(line, "name").unwrap_or_default();
            match tool.as_str() {
                "search_files" => {
                    let q = extract_json_str(line, "query").unwrap_or_default();
                    let limit = extract_json_usize(line, "limit").unwrap_or(30).clamp(1, 200);
                    match idx.search(
                        &q,
                        SearchOptions {
                            limit,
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
                                json_esc(&text)
                            )
                        }
                        Err(e) => format!(
                            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}",
                            json_esc(&e)
                        ),
                    }
                }
                "search_content" => {
                    let fq = extract_json_str(line, "file_query").unwrap_or_default();
                    let needle = extract_json_str(line, "text").unwrap_or_default();
                    let limit = extract_json_usize(line, "limit").unwrap_or(30).clamp(1, 200);
                    match idx.search(
                        &fq,
                        SearchOptions {
                            limit: 500,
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
                            let hits = search_content(&paths, &needle, limit);
                            let mut text = String::new();
                            for h in &hits {
                                text.push_str(&format!("{}:{}: {}\n", h.path, h.line_no, h.line_text));
                            }
                            if text.is_empty() {
                                text.push_str("No matching lines.");
                            }
                            format!(
                                "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}]}}",
                                json_esc(&text)
                            )
                        }
                        Err(e) => format!(
                            "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":true}}",
                            json_esc(&e)
                        ),
                    }
                }
                other => {
                    return Some(format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
                        json_esc(&format!("unknown tool: {other}"))
                    ));
                }
            }
        }
        other => {
            return Some(format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"error\":{{\"code\":-32601,\"message\":{}}}}}",
                json_esc(&format!("method not found: {other}"))
            ));
        }
    };

    Some(format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id_raw},\"result\":{result_json}}}"
    ))
}

fn json_esc(s: &str) -> String {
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

fn extract_json_id(src: &str) -> Option<String> {
    let pos = src.find("\"id\"")?;
    let colon = src[pos + 4..].find(':')?;
    let rest = src[pos + 4 + colon + 1..].trim_start();
    if let Some(after_quote) = rest.strip_prefix('"') {
        let mut out = String::from("\"");
        let mut escaped = false;
        for ch in after_quote.chars() {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(out);
            }
        }
        None
    } else {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '-')
            .unwrap_or(rest.len());
        (end > 0).then(|| rest[..end].to_owned())
    }
}

fn extract_json_str(src: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = src.find(&needle)?;
    let colon = src[pos + needle.len()..].find(':')?;
    let rest = src[pos + needle.len() + colon + 1..].trim_start();
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    while let Some(ch) = chars.next() {
        if escaped {
            match ch {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    if let Some(c) = parse_unicode_escape(&mut chars) {
                        out.push(c);
                    }
                }
                other => out.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_unicode_escape(chars: &mut std::str::Chars<'_>) -> Option<char> {
    let read_hex4 = |it: &mut std::str::Chars<'_>| -> Option<u16> {
        let mut val = 0u16;
        for _ in 0..4 {
            let d = it.next()?.to_digit(16)? as u16;
            val = (val << 4) | d;
        }
        Some(val)
    };
    let u1 = read_hex4(chars)?;
    if (0xD800..=0xDBFF).contains(&u1) {
        // High surrogate; expect `\uXXXX` low surrogate.
        let mut peek = chars.clone();
        if peek.next() == Some('\\')
            && peek.next() == Some('u')
            && let Some(u2) = read_hex4(&mut peek)
            && (0xDC00..=0xDFFF).contains(&u2)
        {
            *chars = peek;
            let cp = 0x10000 + (((u1 - 0xD800) as u32) << 10) + ((u2 - 0xDC00) as u32);
            return char::from_u32(cp);
        }
        return None;
    }
    char::from_u32(u1 as u32)
}

fn extract_json_usize(src: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{key}\"");
    let pos = src.find(&needle)?;
    let colon = src[pos + needle.len()..].find(':')?;
    let rest = src[pos + needle.len() + colon + 1..].trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::format::ROOT_PARENT;
    use flint_core::{IndexBuilder, RawEntry, VolumeMeta};

    #[test]
    fn mcp_initialize_list_and_search_roundtrip() {
        let dir = std::env::temp_dir().join(format!("flint_mcp_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("engine.rs");
        std::fs::write(&file, "pub fn needle_token() {}\n").unwrap();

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
        assert!(list.contains("search_files") && list.contains("search_content"));

        let sf = handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"engine.rs"}}}"#).unwrap();
        assert!(sf.contains("engine.rs"));

        let sc = handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_content","arguments":{"file_query":"engine.rs","text":"needle_token"}}}"#).unwrap();
        assert!(sc.contains("needle_token") && sc.contains(":1:"));

        let ping =
            handle_jsonrpc_line(&idx, r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#).unwrap();
        assert!(ping.contains("\"result\":{}"));

        // Verify JSON \uXXXX decoding (as sent by Python json.dumps default ensure_ascii=True)
        assert_eq!(
            extract_json_str(r#"{"query":"\u0130stanbul \u015firket"}"#, "query").as_deref(),
            Some("İstanbul şirket")
        );
        assert_eq!(
            extract_json_str(r#"{"query":"hi \uD83D\uDE00"}"#, "query").as_deref(),
            Some("hi 😀")
        );

        drop(idx);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
