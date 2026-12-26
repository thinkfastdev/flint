//! Fast parallel file content search over FLINT-matched candidate files.
//! Zero extra dependencies: uses `memchr::memmem` + `rayon` with binary NUL-byte skipping
//! and a strict per-file size cap so RAM stays tiny.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use memchr::memmem;
use rayon::prelude::*;

use crate::format::{ascii_lower_byte, fold_unicode_lower};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024; // 8 MiB safety cap per file
const MAX_LINE_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentMatch {
    pub path: String,
    pub line_no: usize,
    pub line_text: String,
}

/// Searches `candidate_paths` in parallel for case-insensitive occurrences of `needle`.
/// Skips directories, missing files, unreadable files, binary files (NUL byte in first 4 KB),
/// and files larger than 8 MiB. Stops collecting once `max_matches` hits are found.
pub fn search_content(
    candidate_paths: &[String],
    needle: &str,
    max_matches: usize,
) -> Vec<ContentMatch> {
    let needle = needle.trim();
    if needle.is_empty() || candidate_paths.is_empty() || max_matches == 0 {
        return Vec::new();
    }
    let needle_lower = fold_unicode_lower(needle);
    let is_ascii = needle_lower.is_ascii();
    let finder = memmem::Finder::new(needle_lower.as_bytes());
    let found_total = AtomicUsize::new(0);

    let mut matches: Vec<ContentMatch> = candidate_paths
        .par_iter()
        .flat_map_iter(|path| {
            if found_total.load(Ordering::Relaxed) >= max_matches {
                return Vec::new();
            }
            let hits = scan_single_file(path, &finder, is_ascii, 5);
            if !hits.is_empty() {
                found_total.fetch_add(hits.len(), Ordering::Relaxed);
            }
            hits
        })
        .collect();

    matches.sort_unstable_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line_no.cmp(&b.line_no)));
    matches.truncate(max_matches);
    matches
}

fn scan_single_file(
    path: &str,
    finder: &memmem::Finder<'_>,
    is_ascii: bool,
    per_file_limit: usize,
) -> Vec<ContentMatch> {
    let p = Path::new(path);
    let Ok(meta) = std::fs::metadata(p) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
        return Vec::new();
    }
    let Ok(f) = File::open(p) else {
        return Vec::new();
    };
    let mut buf = Vec::with_capacity(meta.len().min(MAX_FILE_BYTES) as usize);
    if f.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).is_err()
        || buf.is_empty()
        || buf.len() as u64 > MAX_FILE_BYTES
    {
        return Vec::new();
    }
    // Binary check in first 4 KiB
    if buf[..buf.len().min(4096)].contains(&0) {
        return Vec::new();
    }

    let mut hits = Vec::new();
    let mut lower_buf = Vec::new();

    for (line_idx, raw_line) in buf.split(|&b| b == b'\n').enumerate() {
        if hits.len() >= per_file_limit {
            break;
        }
        let line_bytes = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line_bytes.is_empty() {
            continue;
        }
        let matched = if is_ascii && line_bytes.is_ascii() {
            lower_buf.clear();
            lower_buf.extend(line_bytes.iter().map(|&b| ascii_lower_byte(b)));
            finder.find(&lower_buf).is_some()
        } else {
            let text = String::from_utf8_lossy(line_bytes);
            let folded = fold_unicode_lower(&text);
            finder.find(folded.as_bytes()).is_some()
        };
        if matched {
            let text = String::from_utf8_lossy(line_bytes);
            let clipped: String = text.trim_start().chars().take(MAX_LINE_CHARS).collect();
            hits.push(ContentMatch {
                path: path.to_owned(),
                line_no: line_idx + 1,
                line_text: clipped,
            });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_text_case_insensitively_and_skips_binaries() {
        let dir = std::env::temp_dir().join(format!("flint_content_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let txt = dir.join("notes.rs");
        let bin = dir.join("blob.dat");
        std::fs::write(&txt, "fn main() {\n    // İstanbul Target Line\n}\n").unwrap();
        std::fs::write(&bin, b"abc\0\0istanbul\0xyz").unwrap();

        let paths = vec![
            txt.to_string_lossy().into_owned(),
            bin.to_string_lossy().into_owned(),
        ];
        let hits = search_content(&paths, "istanbul target", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line_no, 2);
        assert!(hits[0].line_text.contains("Target"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
