use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::{Regex, RegexBuilder};

use crate::format::{BlockFilter, fold_unicode_lower};

static LOCAL_TZ_OFFSET_SECS: AtomicI64 = AtomicI64::new(0);

/// Sets the local UTC offset in seconds (e.g. `+10800` for UTC+3) so `dm:today`, `dm:yesterday`,
/// and `dm:YYYY-MM-DD` match the user's local calendar day.
pub fn set_local_tz_offset_secs(offset_secs: i64) {
    LOCAL_TZ_OFFSET_SECS.store(offset_secs, Ordering::Relaxed);
}

pub fn local_tz_offset_secs() -> i64 {
    LOCAL_TZ_OFFSET_SECS.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortField {
    Score,
    Name,
    Path,
    Size,
    DateModified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

#[derive(Clone, Debug)]
pub struct Query {
    pub raw: String,
    pub groups: Vec<AndGroup>,
    pub has_explicit_fuzzy: bool,
    pub is_empty: bool,
}

#[derive(Clone, Debug)]
pub struct AndGroup {
    pub terms: Vec<Term>,
    /// Precomputed 256-bit trigram mask for positive ASCII name terms in this AND group.
    pub block_mask: BlockFilter,
    pub needs_cold_meta: bool,
    pub needs_path: bool,
}

#[derive(Clone, Debug)]
pub struct Term {
    pub negated: bool,
    pub kind: TermKind,
}

#[derive(Clone, Debug)]
pub enum TermKind {
    Substring {
        needle: String,
        needle_lower: String,
        is_ascii: bool,
        case_sensitive: bool,
        in_path: bool,
    },
    Wildcard {
        pattern_lower: String,
        in_path: bool,
    },
    Regex {
        regex: Regex,
        in_path: bool,
    },
    Fuzzy {
        needle: String,
    },
    Ext {
        exts: Vec<String>,
    },
    IsDir(bool),
    SizeRange {
        min: Option<u64>,
        max: Option<u64>,
    },
    DateModifiedRange {
        min_secs: Option<i64>,
        max_secs: Option<i64>,
    },
}

/// Parses an Everything-compatible + fuzzy query string into a compiled `Query`.
pub fn parse_query(input: &str) -> Result<Query, String> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    parse_query_with_tz(input, now_secs, local_tz_offset_secs())
}

/// Parses a query with an explicit UTC timestamp and local timezone offset (seconds east of UTC).
pub fn parse_query_with_tz(
    input: &str,
    now_secs: i64,
    tz_offset_secs: i64,
) -> Result<Query, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Query {
            raw: String::new(),
            groups: Vec::new(),
            has_explicit_fuzzy: false,
            is_empty: true,
        });
    }

    let tokens = tokenize(trimmed);
    let mut groups = Vec::new();
    let mut current_terms = Vec::new();
    let mut has_explicit_fuzzy = false;

    for tok in tokens {
        if tok == "|" {
            if !current_terms.is_empty() {
                groups.push(compile_group(std::mem::take(&mut current_terms)));
            }
            continue;
        }
        let term = parse_term(&tok, now_secs, tz_offset_secs)?;
        if matches!(term.kind, TermKind::Fuzzy { .. }) {
            has_explicit_fuzzy = true;
        }
        current_terms.push(term);
    }
    if !current_terms.is_empty() {
        groups.push(compile_group(current_terms));
    }

    Ok(Query {
        raw: trimmed.to_owned(),
        groups,
        has_explicit_fuzzy,
        is_empty: false,
    })
}

fn compile_group(mut terms: Vec<Term>) -> AndGroup {
    // Reorder terms by evaluation cost so cheap filename checks always run BEFORE path
    // reconstruction, regex, or fuzzy matching.
    terms.sort_by_key(|t| match &t.kind {
        TermKind::IsDir(_) | TermKind::Ext { .. } => 0u8,
        TermKind::SizeRange { .. } | TermKind::DateModifiedRange { .. } => 1,
        TermKind::Substring { in_path: false, .. } | TermKind::Wildcard { in_path: false, .. } => 2,
        TermKind::Regex { in_path: false, .. } | TermKind::Fuzzy { .. } => 3,
        TermKind::Substring { in_path: true, .. }
        | TermKind::Wildcard { in_path: true, .. }
        | TermKind::Regex { in_path: true, .. } => 4,
    });

    let mut block_mask = BlockFilter::empty();
    let mut needs_cold_meta = false;
    let mut needs_path = false;

    for t in &terms {
        match &t.kind {
            TermKind::Substring {
                needle_lower,
                is_ascii,
                in_path,
                ..
            } => {
                if *in_path {
                    needs_path = true;
                } else if !t.negated && *is_ascii && needle_lower.len() >= 3 {
                    let m = BlockFilter::from_query_bytes(needle_lower.as_bytes());
                    block_mask.merge_or(&m);
                }
            }
            TermKind::Wildcard {
                pattern_lower,
                in_path,
            } => {
                if *in_path {
                    needs_path = true;
                } else if !t.negated && pattern_lower.is_ascii() {
                    // Extract literal runs between '*' and '?' for trigram acceleration.
                    for lit in pattern_lower.split(['*', '?']) {
                        if lit.len() >= 3 {
                            let m = BlockFilter::from_query_bytes(lit.as_bytes());
                            block_mask.merge_or(&m);
                        }
                    }
                }
            }
            TermKind::Regex { in_path, .. } => {
                if *in_path {
                    needs_path = true;
                }
            }
            TermKind::Ext { exts } => {
                // Single positive extension like `ext:toml` also constrains ".toml" trigram!
                if !t.negated && exts.len() == 1 && exts[0].is_ascii() && exts[0].len() >= 2 {
                    let dotted = format!(".{}", exts[0]);
                    if dotted.len() >= 3 {
                        let m = BlockFilter::from_query_bytes(dotted.as_bytes());
                        block_mask.merge_or(&m);
                    }
                }
            }
            TermKind::SizeRange { .. } | TermKind::DateModifiedRange { .. } => {
                needs_cold_meta = true;
            }
            TermKind::Fuzzy { .. } | TermKind::IsDir(_) => {}
        }
    }

    AndGroup {
        terms,
        block_mask,
        needs_cold_meta,
        needs_path,
    }
}

/// Splits input into whitespace-separated tokens, respecting `"..."` quotes and standalone/inline `|`.
fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in input.chars() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
            }
            '|' if !in_quotes && !is_regex_token(&cur) => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                tokens.push("|".to_owned());
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_regex_token(tok: &str) -> bool {
    let t = tok.strip_prefix('!').unwrap_or(tok);
    t.len() >= 3
        && (t[..3].eq_ignore_ascii_case("re:")
            || (t.len() >= 6 && t[..6].eq_ignore_ascii_case("regex:")))
}

fn parse_term(raw: &str, now_secs: i64, tz_offset_secs: i64) -> Result<Term, String> {
    let (negated, body) = if let Some(rest) = raw.strip_prefix('!') {
        if rest.is_empty() {
            return Ok(Term {
                negated: false,
                kind: make_substring("!", false, false),
            });
        }
        (true, rest)
    } else {
        (false, raw)
    };

    // Fuzzy prefix `~query`
    if let Some(rest) = body.strip_prefix('~')
        && !rest.is_empty()
    {
        return Ok(Term {
            negated,
            kind: TermKind::Fuzzy {
                needle: rest.to_owned(),
            },
        });
    }

    // Check Everything-style `modifier:value`
    if let Some((prefix, val)) = body.split_once(':') {
        let p = prefix.to_ascii_lowercase();
        match p.as_str() {
            "ext" => {
                let exts: Vec<String> = val
                    .split([';', ','])
                    .map(|s| fold_unicode_lower(s.trim().trim_start_matches('.')))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !exts.is_empty() {
                    return Ok(Term {
                        negated,
                        kind: TermKind::Ext { exts },
                    });
                }
            }
            "file" | "files" if val.is_empty() => {
                return Ok(Term {
                    negated,
                    kind: TermKind::IsDir(false),
                });
            }
            "folder" | "folders" | "dir" if val.is_empty() => {
                return Ok(Term {
                    negated,
                    kind: TermKind::IsDir(true),
                });
            }
            "path" if !val.is_empty() => {
                let norm = val.replace('/', "\\");
                return Ok(Term {
                    negated,
                    kind: make_wildcard_or_sub(&norm, false, true),
                });
            }
            "case" if !val.is_empty() => {
                let in_path = val.contains('\\') || val.contains('/');
                let norm = if in_path {
                    val.replace('/', "\\")
                } else {
                    val.to_owned()
                };
                return Ok(Term {
                    negated,
                    kind: make_substring(&norm, true, in_path),
                });
            }
            "regex" | "re" if !val.is_empty() => {
                let re = RegexBuilder::new(val)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| format!("invalid regex '{val}': {e}"))?;
                return Ok(Term {
                    negated,
                    kind: TermKind::Regex {
                        regex: re,
                        in_path: false,
                    },
                });
            }
            "size" if !val.is_empty() => {
                let (min, max) = parse_size_filter(val)?;
                return Ok(Term {
                    negated,
                    kind: TermKind::SizeRange { min, max },
                });
            }
            "dm" | "datemodified" if !val.is_empty() => {
                let (min_secs, max_secs) = parse_date_filter(val, now_secs, tz_offset_secs)?;
                return Ok(Term {
                    negated,
                    kind: TermKind::DateModifiedRange { min_secs, max_secs },
                });
            }
            _ => {
                // Fall through: might be a Windows drive path like `C:\Users` or `E:\Coding`!
            }
        }
    }

    let in_path = body.contains('\\') || body.contains('/');
    let norm = if in_path {
        body.replace('/', "\\")
    } else {
        body.to_owned()
    };

    Ok(Term {
        negated,
        kind: make_wildcard_or_sub(&norm, false, in_path),
    })
}

fn make_wildcard_or_sub(val: &str, case_sensitive: bool, in_path: bool) -> TermKind {
    if !case_sensitive && (val.contains('*') || val.contains('?')) {
        // Fast-path: `*.rs`, `*.pdf`, etc. become O(1) interned `Ext` lookups!
        if !in_path
            && let Some(ext) = val.strip_prefix("*.")
            && !ext.is_empty()
            && ext.len() <= 16
            && !ext.contains('*')
            && !ext.contains('?')
            && !ext.contains('.')
        {
            return TermKind::Ext {
                exts: vec![fold_unicode_lower(ext)],
            };
        }
        TermKind::Wildcard {
            pattern_lower: fold_unicode_lower(val),
            in_path,
        }
    } else {
        make_substring(val, case_sensitive, in_path)
    }
}

fn make_substring(val: &str, case_sensitive: bool, in_path: bool) -> TermKind {
    let lower = fold_unicode_lower(val);
    let is_ascii = val.is_ascii() && lower.is_ascii();
    TermKind::Substring {
        needle: val.to_owned(),
        needle_lower: lower,
        is_ascii,
        case_sensitive,
        in_path,
    }
}

fn parse_size_filter(val: &str) -> Result<(Option<u64>, Option<u64>), String> {
    let s = val.trim().to_ascii_lowercase();
    match s.as_str() {
        "empty" => return Ok((Some(0), Some(0))),
        "tiny" => return Ok((Some(1), Some(10 * 1024))),
        "small" => return Ok((Some(10 * 1024), Some(100 * 1024))),
        "medium" => return Ok((Some(100 * 1024), Some(1024 * 1024))),
        "large" => return Ok((Some(1024 * 1024), Some(16 * 1024 * 1024))),
        "huge" => return Ok((Some(16 * 1024 * 1024), Some(128 * 1024 * 1024))),
        "gigantic" => return Ok((Some(128 * 1024 * 1024), None)),
        _ => {}
    }

    if let Some((a, b)) = s.split_once("..") {
        let min = if a.is_empty() {
            None
        } else {
            Some(parse_byte_size(a)?)
        };
        let max = if b.is_empty() {
            None
        } else {
            Some(parse_byte_size(b)?)
        };
        return Ok((min, max));
    }
    if let Some(rest) = s.strip_prefix(">=") {
        return Ok((Some(parse_byte_size(rest)?), None));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Ok((Some(parse_byte_size(rest)?.saturating_add(1)), None));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Ok((None, Some(parse_byte_size(rest)?)));
    }
    if let Some(rest) = s.strip_prefix('<') {
        let v = parse_byte_size(rest)?;
        return Ok((None, Some(v.saturating_sub(1))));
    }
    let exact = parse_byte_size(&s)?;
    Ok((Some(exact), Some(exact)))
}

fn parse_byte_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num_str, unit) = s.split_at(split);
    let num: f64 = num_str
        .parse()
        .map_err(|_| format!("invalid size number '{s}'"))?;
    if !num.is_finite() || num < 0.0 {
        return Err(format!("invalid size number '{s}'"));
    }
    let mult: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        other => return Err(format!("unknown size unit '{other}'")),
    };
    Ok((num * mult).max(0.0) as u64)
}

fn parse_date_filter(
    val: &str,
    now_secs: i64,
    tz_offset_secs: i64,
) -> Result<(Option<i64>, Option<i64>), String> {
    let s = val.trim().to_ascii_lowercase();
    const DAY: i64 = 86_400;
    // Compute local midnight and convert back to UTC epoch seconds for direct comparison.
    let local_now = now_secs.saturating_add(tz_offset_secs);
    let start_of_today = local_now - local_now.rem_euclid(DAY) - tz_offset_secs;

    match s.as_str() {
        "today" => return Ok((Some(start_of_today), None)),
        "yesterday" => return Ok((Some(start_of_today - DAY), Some(start_of_today - 1))),
        "thisweek" | "week" => return Ok((Some(start_of_today - 7 * DAY), None)),
        "thismonth" | "month" => return Ok((Some(start_of_today - 30 * DAY), None)),
        "thisyear" | "year" => return Ok((Some(start_of_today - 365 * DAY), None)),
        _ => {}
    }

    if let Some((a, b)) = s.split_once("..") {
        let min = if a.is_empty() {
            None
        } else {
            Some(parse_iso_date(a)? - tz_offset_secs)
        };
        let max = if b.is_empty() {
            None
        } else {
            Some(parse_iso_date(b)? - tz_offset_secs + DAY - 1)
        };
        return Ok((min, max));
    }

    if let Some(rest) = s.strip_prefix("last") {
        if let Some(days) = rest
            .strip_suffix('d')
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|&d| d >= 0)
        {
            return Ok((Some(now_secs - days * DAY), None));
        }
        if let Some(hours) = rest
            .strip_suffix('h')
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|&h| h >= 0)
        {
            return Ok((Some(now_secs - hours * 3600), None));
        }
        if let Some(mins) = rest
            .strip_suffix('m')
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|&m| m >= 0)
        {
            return Ok((Some(now_secs - mins * 60), None));
        }
    }

    if let Some(rest) = s.strip_prefix(">=") {
        return Ok((Some(parse_iso_date(rest)? - tz_offset_secs), None));
    }
    if let Some(rest) = s.strip_prefix('>') {
        return Ok((Some(parse_iso_date(rest)? - tz_offset_secs + DAY), None));
    }
    if let Some(rest) = s.strip_prefix("<=") {
        return Ok((None, Some(parse_iso_date(rest)? - tz_offset_secs + DAY - 1)));
    }
    if let Some(rest) = s.strip_prefix('<') {
        return Ok((None, Some(parse_iso_date(rest)? - tz_offset_secs - 1)));
    }

    let day_start = parse_iso_date(&s)? - tz_offset_secs;
    Ok((Some(day_start), Some(day_start + DAY - 1)))
}

/// Parses `YYYY-MM-DD` to Unix seconds (UTC midnight) using Howard Hinnant's civil-from-days formula.
fn parse_iso_date(s: &str) -> Result<i64, String> {
    let parts: Vec<&str> = s.trim().split('-').collect();
    if parts.len() != 3 {
        return Err(format!("invalid date '{s}', expected YYYY-MM-DD"));
    }
    let y: i64 = parts[0]
        .parse()
        .map_err(|_| format!("invalid year in '{s}'"))?;
    let m: i64 = parts[1]
        .parse()
        .map_err(|_| format!("invalid month in '{s}'"))?;
    let d: i64 = parts[2]
        .parse()
        .map_err(|_| format!("invalid day in '{s}'"))?;
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(format!("date out of range '{s}'"));
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = y_adj - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Ok(days * 86_400)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y.rem_euclid(4) == 0 && y.rem_euclid(100) != 0) || y.rem_euclid(400) == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}
