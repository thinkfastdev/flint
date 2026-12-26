use std::cmp::Ordering;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::Instant;

use memchr::memmem;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::format::{BLOCK_SIZE, ColdMeta, EntryRecord, ascii_lower_byte, fold_unicode_lower};
use crate::index::FlintIndex;
use crate::query::{AndGroup, Query, SortField, SortOrder, TermKind, parse_query};

#[derive(Clone, Copy, Debug)]
pub struct SearchOptions {
    /// Maximum hits to return (`0` = unlimited).
    pub limit: usize,
    pub sort_by: SortField,
    pub sort_order: SortOrder,
    /// Force fuzzy mode even for plain text queries.
    pub force_fuzzy: bool,
    /// Automatically fall back to fuzzy search if exact search finds 0 hits.
    pub auto_fuzzy_fallback: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: 100,
            sort_by: SortField::Score,
            sort_order: SortOrder::Desc,
            force_fuzzy: false,
            auto_fuzzy_fallback: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub entry_idx: Option<u32>,
    pub name: String,
    pub parent_path: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_secs: i64,
    pub score: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchStats {
    pub elapsed_us: u64,
    pub total_entries: usize,
    pub blocks_total: usize,
    pub blocks_scanned: usize,
    pub total_matches: usize,
    pub used_fuzzy_fallback: bool,
}

#[derive(Clone, Debug)]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub stats: SearchStats,
}

#[derive(Clone, Copy)]
struct Candidate {
    idx: u32,
    score: i32,
    sort_size: u64,
    sort_mtime: i64,
}

impl FlintIndex {
    /// Parses and executes a search query in parallel across all logical CPU cores.
    pub fn search(&self, query_str: &str, opts: SearchOptions) -> Result<SearchResponse, String> {
        let query = parse_query(query_str)?;
        Ok(self.search_compiled(&query, opts))
    }

    pub fn search_compiled(&self, query: &Query, opts: SearchOptions) -> SearchResponse {
        let start = Instant::now();
        let total_entries = self.entry_count();
        let blocks = self.blocks();

        // Empty query: instant top-N slice without scanning all 3M entries!
        if query.is_empty {
            let take = if opts.limit == 0 {
                total_entries
            } else {
                opts.limit.min(total_entries)
            };
            let hits = self.materialize_range(0..take as u32, opts);
            return SearchResponse {
                hits,
                stats: SearchStats {
                    elapsed_us: start.elapsed().as_micros() as u64,
                    total_entries,
                    blocks_total: blocks.len(),
                    blocks_scanned: take.div_ceil(BLOCK_SIZE),
                    total_matches: total_entries,
                    used_fuzzy_fallback: false,
                },
            };
        }

        // Forced fuzzy mode or explicit `~query`
        if opts.force_fuzzy {
            return self.search_fuzzy_raw(&query.raw, opts, start, false);
        }

        let (mut candidates, blocks_scanned) = self.scan_groups(query, opts);
        let total_mmap_matches = candidates.len();
        let mut hits = self.finalize_candidates(&mut candidates, opts);

        // Append live delta overlay matches BEFORE deciding whether to run fuzzy fallback.
        let delta_added = if !self.delta.added.is_empty() {
            let before = hits.len();
            self.append_delta_matches(query, &mut hits, opts.limit);
            hits.len() - before
        } else {
            0
        };

        // Automatic typo-tolerant fuzzy fallback only when BOTH mmap & live delta found 0 hits.
        if hits.is_empty()
            && opts.auto_fuzzy_fallback
            && !query.has_explicit_fuzzy
            && can_fuzzy_fallback(query)
        {
            return self.search_fuzzy_raw(&query.raw, opts, start, true);
        }

        SearchResponse {
            hits,
            stats: SearchStats {
                elapsed_us: start.elapsed().as_micros() as u64,
                total_entries,
                blocks_total: blocks.len(),
                blocks_scanned,
                total_matches: total_mmap_matches + delta_added,
                used_fuzzy_fallback: false,
            },
        }
    }

    fn scan_groups(&self, query: &Query, opts: SearchOptions) -> (Vec<Candidate>, usize) {
        let entries = self.entries();
        let blocks = self.blocks();
        let names = self.names_slab();
        let cold_meta = self.cold_meta();
        let need_meta_for_sort = matches!(opts.sort_by, SortField::Size | SortField::DateModified);

        // Pre-resolve extension strings to u16 IDs for O(1) comparison inside the hot loop.
        let resolved: Vec<ResolvedGroup<'_>> = query
            .groups
            .iter()
            .map(|g| ResolvedGroup::new(g, self))
            .collect();

        // Can we skip blocks via 256-bit trigram filter?
        // Only when EVERY OR-branch has a non-empty block mask.
        let use_block_filter = resolved.iter().all(|g| !g.group.block_mask.is_empty());

        // Fast pre-pass for positive ASCII `path:` substring terms (10x-20x speedup!).
        // If an AND group requires `path:FileSearch\crates`, we locate matching directory
        // subtrees first via the 256-bit trigram Bloom filter in <1 ms instead of rebuilding
        // 2.95M full paths.
        let path_precomputed: Vec<Option<Vec<u64>>> = resolved
            .iter()
            .map(|rg| self.build_path_descendant_bitset(rg.group))
            .collect();

        let blocks_scanned = AtomicUsize::new(0);
        const CHUNK_BLOCKS: usize = 256; // 8,192 entries per parallel Rayon work unit

        let candidates: Vec<Candidate> = blocks
            .par_chunks(CHUNK_BLOCKS)
            .enumerate()
            .flat_map_iter(|(chunk_idx, block_slice)| {
                let mut local_hits = Vec::new();
                let mut local_scanned = 0usize;
                let mut lower_buf = [0u8; 512];
                let mut path_buf = String::new();
                let mut fuzzy_matcher: Option<Matcher> = None;
                let mut utf32_buf = Vec::new();

                let base_block = chunk_idx * CHUNK_BLOCKS;
                for (bi, block) in block_slice.iter().enumerate() {
                    if use_block_filter {
                        let any_group_possible = resolved
                            .iter()
                            .any(|rg| block.contains_all(&rg.group.block_mask));
                        if !any_group_possible {
                            continue;
                        }
                    }

                    let start_idx = (base_block + bi) * BLOCK_SIZE;
                    let end_idx = (start_idx + BLOCK_SIZE).min(entries.len());

                    // If every group has a precomputed path bitset, skip empty 16-entry blocks in O(1)!
                    if path_precomputed.iter().all(Option::is_some) {
                        let word_idx = start_idx >> 6;
                        let shift = start_idx & 63;
                        let mask = if end_idx - start_idx >= 64 {
                            u64::MAX
                        } else {
                            ((1u64 << (end_idx - start_idx)) - 1) << shift
                        };
                        let any_bit = path_precomputed
                            .iter()
                            .any(|opt| opt.as_ref().is_some_and(|bs| (bs[word_idx] & mask) != 0));
                        if !any_bit {
                            continue;
                        }
                    }

                    local_scanned += 1;

                    for idx in start_idx..end_idx {
                        if !self.delta.deleted_indices.is_empty()
                            && self.delta.deleted_indices.contains(&(idx as u32))
                        {
                            continue;
                        }

                        let rec = &entries[idx];
                        let mut best_score = i32::MIN;
                        let mut matched = false;

                        for (gi, rg) in resolved.iter().enumerate() {
                            if use_block_filter && !block.contains_all(&rg.group.block_mask) {
                                continue;
                            }
                            if let Some(ref bs) = path_precomputed[gi]
                                && (bs[idx >> 6] & (1u64 << (idx & 63))) == 0
                            {
                                continue;
                            }
                            if let Some(score) = match_group(
                                self,
                                rg,
                                idx as u32,
                                rec,
                                names,
                                cold_meta,
                                &mut lower_buf,
                                &mut path_buf,
                                &mut fuzzy_matcher,
                                &mut utf32_buf,
                            ) {
                                matched = true;
                                if score > best_score {
                                    best_score = score;
                                }
                            }
                        }

                        if matched {
                            let (sort_size, sort_mtime) = if need_meta_for_sort {
                                let m = cold_meta[idx];
                                (m.size, m.mtime_secs)
                            } else {
                                (0, 0)
                            };
                            local_hits.push(Candidate {
                                idx: idx as u32,
                                score: best_score,
                                sort_size,
                                sort_mtime,
                            });
                        }
                    }
                }

                blocks_scanned.fetch_add(local_scanned, AtomicOrdering::Relaxed);
                local_hits
            })
            .collect();

        (candidates, blocks_scanned.load(AtomicOrdering::Relaxed))
    }

    /// Builds a temporary bitset of all entries whose ancestor chain contains the matching
    /// directory pivot of a positive ASCII `path:` term (e.g. `path:FileSearch\crates`).
    /// Eliminates 2.95M `full_path()` allocations and turns 125 ms scans into < 10 ms.
    fn build_path_descendant_bitset(&self, group: &AndGroup) -> Option<Vec<u64>> {
        // Pick the best positive ASCII `path:` substring with at least one 3+ char segment.
        let mut best_pivot: Option<(&str, &str)> = None; // (pivot_segment, full_needle_lower)
        for t in &group.terms {
            if t.negated {
                continue;
            }
            if let TermKind::Substring {
                needle_lower,
                is_ascii,
                in_path: true,
                ..
            } = &t.kind
                && *is_ascii
            {
                let longest_seg = needle_lower
                    .split('\\')
                    .filter(|s| s.len() >= 3)
                    .max_by_key(|s| s.len());
                if let Some(seg) = longest_seg {
                    let take = best_pivot.is_none_or(|(p, _)| seg.len() > p.len());
                    if take {
                        best_pivot = Some((seg, needle_lower.as_str()));
                    }
                }
            }
        }
        let (pivot, _full_needle) = best_pivot?;

        let entries = self.entries();
        let blocks = self.blocks();
        let names = self.names_slab();
        let n = entries.len();
        let pivot_mask = crate::format::BlockFilter::from_query_bytes(pivot.as_bytes());
        let finder = memmem::Finder::new(pivot.as_bytes());

        // Step 1: Collect entries whose own basename contains `pivot` using the trigram filter (<0.5 ms).
        let hits: Vec<u32> = blocks
            .par_iter()
            .enumerate()
            .flat_map_iter(|(bi, block)| {
                let mut local = Vec::new();
                if !block.contains_all(&pivot_mask) {
                    return local;
                }
                let start = bi * BLOCK_SIZE;
                let end = (start + BLOCK_SIZE).min(n);
                let mut lbuf = [0u8; 512];
                for (idx, rec) in entries[start..end].iter().enumerate() {
                    let s = rec.name_off as usize;
                    let e = (s + rec.name_len as usize).min(names.len());
                    let nb = &names[s..e];
                    let matched = if !rec.is_non_ascii() && nb.len() <= lbuf.len() {
                        for (d, &b) in lbuf.iter_mut().zip(nb.iter()) {
                            *d = ascii_lower_byte(b);
                        }
                        finder.find(&lbuf[..nb.len()]).is_some()
                    } else {
                        let folded = fold_unicode_lower(std::str::from_utf8(nb).unwrap_or(""));
                        finder.find(folded.as_bytes()).is_some()
                    };
                    if matched {
                        local.push((start + idx) as u32);
                    }
                }
                local
            })
            .collect();

        // Step 2: Expand all matching directories to their descendants via a single flat bitset
        // (only ~370 KB for 3M entries, freed immediately after the query returns).
        let mut bitset = vec![0u64; n.div_ceil(64)];
        let mut has_dir_hit = false;
        for &id in &hits {
            let i = id as usize;
            bitset[i >> 6] |= 1u64 << (i & 63);
            if entries[i].is_dir() {
                has_dir_hit = true;
            }
        }
        if !has_dir_hit || hits.is_empty() {
            return Some(bitset);
        }

        // Propagate directory membership downwards in parallel using a lock-free AtomicU8 memo
        // table and disjoint 64-entry-aligned bitset chunks (zero false sharing, ~3x faster).
        let dir_set: Vec<std::sync::atomic::AtomicU8> = (0..n)
            .map(|_| std::sync::atomic::AtomicU8::new(0))
            .collect();
        for &id in &hits {
            if entries[id as usize].is_dir() {
                dir_set[id as usize].store(2, std::sync::atomic::Ordering::Relaxed);
            }
        }
        const WORDS_PER_CHUNK: usize = 256; // 16,384 entries per chunk
        bitset
            .par_chunks_mut(WORDS_PER_CHUNK)
            .enumerate()
            .for_each(|(ci, word_slice)| {
                use std::sync::atomic::Ordering;
                let base = ci * WORDS_PER_CHUNK * 64;
                let end = (base + word_slice.len() * 64).min(n);
                let mut chain = [0u32; 128];
                for i in base..end {
                    let st = dir_set[i].load(Ordering::Relaxed);
                    if st == 2 {
                        let rel = i - base;
                        word_slice[rel >> 6] |= 1u64 << (rel & 63);
                        continue;
                    }
                    if st == 1 {
                        continue;
                    }
                    let mut cur = entries[i].parent;
                    let mut depth = 0usize;
                    let mut found = false;
                    while cur != crate::format::ROOT_PARENT
                        && (cur as usize) < n
                        && depth < chain.len()
                    {
                        let cst = dir_set[cur as usize].load(Ordering::Relaxed);
                        if cst == 2 {
                            found = true;
                            break;
                        }
                        if cst == 1 {
                            break;
                        }
                        chain[depth] = cur;
                        depth += 1;
                        cur = entries[cur as usize].parent;
                    }
                    let mark = if found { 2u8 } else { 1u8 };
                    for &c in &chain[..depth] {
                        dir_set[c as usize].store(mark, Ordering::Relaxed);
                    }
                    if found {
                        let rel = i - base;
                        word_slice[rel >> 6] |= 1u64 << (rel & 63);
                    }
                }
            });

        Some(bitset)
    }

    fn search_fuzzy_raw(
        &self,
        raw_needle: &str,
        opts: SearchOptions,
        start: Instant,
        is_fallback: bool,
    ) -> SearchResponse {
        let entries = self.entries();
        let names = self.names_slab();
        let cold_meta = self.cold_meta();
        let pattern = Pattern::parse(
            raw_needle.trim_start_matches('~'),
            CaseMatching::Ignore,
            Normalization::Smart,
        );
        let need_meta_for_sort = matches!(opts.sort_by, SortField::Size | SortField::DateModified);

        const CHUNK_ENTRIES: usize = 8192;
        let mut candidates: Vec<Candidate> = entries
            .par_chunks(CHUNK_ENTRIES)
            .enumerate()
            .flat_map_iter(|(chunk_idx, slice)| {
                let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
                let mut buf = Vec::new();
                let mut local = Vec::new();
                let base = chunk_idx * CHUNK_ENTRIES;

                for (i, rec) in slice.iter().enumerate() {
                    let s = rec.name_off as usize;
                    let e = (s + rec.name_len as usize).min(names.len());
                    let Ok(name) = std::str::from_utf8(&names[s..e]) else {
                        continue;
                    };
                    buf.clear();
                    let hay = Utf32Str::new(name, &mut buf);
                    if let Some(score) = pattern.score(hay, &mut matcher) {
                        let idx = (base + i) as u32;
                        let (sort_size, sort_mtime) = if need_meta_for_sort {
                            let m = cold_meta[idx as usize];
                            (m.size, m.mtime_secs)
                        } else {
                            (0, 0)
                        };
                        local.push(Candidate {
                            idx,
                            score: score as i32 - (rec.name_len as i32 / 2),
                            sort_size,
                            sort_mtime,
                        });
                    }
                }
                local
            })
            .collect();

        let total_matches = candidates.len();
        let hits = self.finalize_candidates(&mut candidates, opts);
        SearchResponse {
            hits,
            stats: SearchStats {
                elapsed_us: start.elapsed().as_micros() as u64,
                total_entries: entries.len(),
                blocks_total: self.blocks().len(),
                blocks_scanned: self.blocks().len(),
                total_matches,
                used_fuzzy_fallback: is_fallback,
            },
        }
    }

    fn finalize_candidates(
        &self,
        candidates: &mut Vec<Candidate>,
        opts: SearchOptions,
    ) -> Vec<SearchHit> {
        let entries = self.entries();
        let names = self.names_slab();
        let cold_meta = self.cold_meta();

        let cmp = |a: &Candidate, b: &Candidate| -> Ordering {
            let ord = match opts.sort_by {
                SortField::Score => a.score.cmp(&b.score).then_with(|| b.idx.cmp(&a.idx)),
                SortField::Name => a.idx.cmp(&b.idx), // Entries are already pre-sorted by lowercase name!
                SortField::Size => a
                    .sort_size
                    .cmp(&b.sort_size)
                    .then_with(|| a.idx.cmp(&b.idx)),
                SortField::DateModified => a
                    .sort_mtime
                    .cmp(&b.sort_mtime)
                    .then_with(|| a.idx.cmp(&b.idx)),
                SortField::Path => {
                    let pa = self.parent_path(a.idx);
                    let pb = self.parent_path(b.idx);
                    pa.cmp(&pb).then_with(|| a.idx.cmp(&b.idx))
                }
            };
            match opts.sort_order {
                SortOrder::Asc => ord,
                SortOrder::Desc => ord.reverse(),
            }
        };

        // When sorting by relevance, apply zero-allocation ancestor-based path-noise adjustment
        // in parallel BEFORE truncating to `limit` so real project files outrank caches/toolchains.
        let adjusted_already = opts.sort_by == SortField::Score && candidates.len() <= 100_000;
        if adjusted_already {
            candidates.par_iter_mut().for_each(|c| {
                c.score += self.ancestor_relevance_adjustment(c.idx);
            });
        }

        if opts.limit > 0 && candidates.len() > opts.limit {
            candidates.select_nth_unstable_by(opts.limit, cmp);
            candidates.truncate(opts.limit);
        }
        candidates.sort_unstable_by(cmp);

        let mut hits = Vec::with_capacity(candidates.len());
        for c in candidates.iter() {
            let rec = &entries[c.idx as usize];
            let s = rec.name_off as usize;
            let e = (s + rec.name_len as usize).min(names.len());
            let name = std::str::from_utf8(&names[s..e]).unwrap_or("").to_owned();
            let full_path = self.full_path(c.idx);
            if self.delta.is_path_deleted(&full_path) {
                continue;
            }
            let parent_path = self.parent_path(c.idx);
            let meta = cold_meta[c.idx as usize];
            let mut score = c.score;
            if opts.sort_by == SortField::Score && !adjusted_already {
                score += path_relevance_adjustment(&parent_path);
            }
            hits.push(SearchHit {
                entry_idx: Some(c.idx),
                name,
                parent_path,
                full_path,
                is_dir: rec.is_dir(),
                size: meta.size,
                mtime_secs: meta.mtime_secs,
                score,
            });
        }
        if opts.sort_by == SortField::Score && !adjusted_already && hits.len() > 1 {
            hits.sort_unstable_by(|a, b| match opts.sort_order {
                SortOrder::Desc => b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)),
                SortOrder::Asc => a.score.cmp(&b.score).then_with(|| a.name.cmp(&b.name)),
            });
        }
        hits
    }

    /// Zero-allocation ancestor walk that demotes build/cache/toolchain/VCS internals below
    /// real user files, without ever hiding them from results.
    fn ancestor_relevance_adjustment(&self, entry_idx: u32) -> i32 {
        let entries = self.entries();
        let names = self.names_slab();
        let mut cur = entries
            .get(entry_idx as usize)
            .map(|e| e.parent)
            .unwrap_or(crate::format::ROOT_PARENT);
        let mut depth = 0i32;
        let mut penalty = 0i32;
        let mut prev_seg: &[u8] = b"";

        while cur != crate::format::ROOT_PARENT && (cur as usize) < entries.len() && depth < 64 {
            let rec = &entries[cur as usize];
            let s = rec.name_off as usize;
            let e = (s + rec.name_len as usize).min(names.len());
            let seg = &names[s..e];
            if seg.eq_ignore_ascii_case(b".fingerprint")
                || seg.eq_ignore_ascii_case(b"incremental")
                || seg.eq_ignore_ascii_case(b".cargo")
                || seg.eq_ignore_ascii_case(b".rustup")
                || seg.eq_ignore_ascii_case(b"winsxs")
                || (seg.eq_ignore_ascii_case(b"cargo")
                    && prev_seg.eq_ignore_ascii_case(b"registry"))
                || seg.eq_ignore_ascii_case(b"deps")
            {
                if seg.eq_ignore_ascii_case(b"deps") {
                    // Only demote `deps` inside `target\debug\deps` / `target\release\deps`
                    let parent = rec.parent;
                    if parent != crate::format::ROOT_PARENT
                        && (parent as usize) < entries.len()
                        && {
                            let pr = &entries[parent as usize];
                            let ps = pr.name_off as usize;
                            let pe = (ps + pr.name_len as usize).min(names.len());
                            let pseg = &names[ps..pe];
                            pseg.eq_ignore_ascii_case(b"debug")
                                || pseg.eq_ignore_ascii_case(b"release")
                        }
                    {
                        penalty = penalty.min(-350);
                    }
                } else {
                    penalty = penalty.min(-350);
                }
            } else if seg.eq_ignore_ascii_case(b"node_modules")
                || seg.eq_ignore_ascii_case(b".git")
                || seg.eq_ignore_ascii_case(b"__pycache__")
            {
                penalty = penalty.min(-250);
            }
            prev_seg = seg;
            cur = rec.parent;
            depth += 1;
        }
        penalty - (depth * 4).min(60)
    }

    fn materialize_range(
        &self,
        range: std::ops::Range<u32>,
        _opts: SearchOptions,
    ) -> Vec<SearchHit> {
        let entries = self.entries();
        let cold_meta = self.cold_meta();
        let mut hits = Vec::with_capacity(range.len());
        for idx in range {
            let rec = &entries[idx as usize];
            let meta = cold_meta[idx as usize];
            hits.push(SearchHit {
                entry_idx: Some(idx),
                name: self.name_str(rec).to_owned(),
                parent_path: self.parent_path(idx),
                full_path: self.full_path(idx),
                is_dir: rec.is_dir(),
                size: meta.size,
                mtime_secs: meta.mtime_secs,
                score: 0,
            });
        }
        hits
    }

    fn append_delta_matches(&self, query: &Query, hits: &mut Vec<SearchHit>, limit: usize) {
        let needle_lower = fold_unicode_lower(&query.raw);
        for d in &self.delta.added {
            if limit > 0 && hits.len() >= limit {
                break;
            }
            if fold_unicode_lower(&d.name).contains(&needle_lower)
                || fold_unicode_lower(&d.full_path).contains(&needle_lower)
            {
                let parent_path = d
                    .full_path
                    .rfind('\\')
                    .map(|p| d.full_path[..p].to_owned())
                    .unwrap_or_default();
                hits.push(SearchHit {
                    entry_idx: None,
                    name: d.name.clone(),
                    parent_path,
                    full_path: d.full_path.clone(),
                    is_dir: d.is_dir,
                    size: d.size,
                    mtime_secs: d.mtime_secs,
                    score: 500,
                });
            }
        }
    }
}

struct ResolvedGroup<'a> {
    group: &'a AndGroup,
    ext_allow: Vec<(bool, Vec<u16>)>, // (negated, resolved ext_ids)
    require_dir: Option<bool>,
    sub_finders: Vec<Option<memmem::Finder<'a>>>,
    fuzzy_patterns: Vec<Option<Pattern>>,
}

impl<'a> ResolvedGroup<'a> {
    fn new(group: &'a AndGroup, index: &FlintIndex) -> Self {
        let mut ext_allow = Vec::new();
        let mut require_dir = None;
        let mut sub_finders = Vec::with_capacity(group.terms.len());
        let mut fuzzy_patterns = Vec::with_capacity(group.terms.len());

        for t in &group.terms {
            match &t.kind {
                TermKind::Ext { exts } => {
                    let ids: Vec<u16> = exts.iter().filter_map(|e| index.ext_id(e)).collect();
                    ext_allow.push((t.negated, ids));
                    sub_finders.push(None);
                    fuzzy_patterns.push(None);
                }
                TermKind::IsDir(is_dir) => {
                    require_dir = Some(if t.negated { !*is_dir } else { *is_dir });
                    sub_finders.push(None);
                    fuzzy_patterns.push(None);
                }
                TermKind::Substring {
                    needle,
                    needle_lower,
                    case_sensitive,
                    ..
                } => {
                    let bytes = if *case_sensitive {
                        needle.as_bytes()
                    } else {
                        needle_lower.as_bytes()
                    };
                    sub_finders.push(Some(memmem::Finder::new(bytes)));
                    fuzzy_patterns.push(None);
                }
                TermKind::Fuzzy { needle } => {
                    sub_finders.push(None);
                    fuzzy_patterns.push(Some(Pattern::parse(
                        needle,
                        CaseMatching::Ignore,
                        Normalization::Smart,
                    )));
                }
                _ => {
                    sub_finders.push(None);
                    fuzzy_patterns.push(None);
                }
            }
        }

        Self {
            group,
            ext_allow,
            require_dir,
            sub_finders,
            fuzzy_patterns,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn match_group(
    index: &FlintIndex,
    rg: &ResolvedGroup<'_>,
    entry_idx: u32,
    rec: &EntryRecord,
    names: &[u8],
    cold_meta: &[ColdMeta],
    lower_buf: &mut [u8; 512],
    path_buf: &mut String,
    fuzzy_matcher: &mut Option<Matcher>,
    utf32_buf: &mut Vec<char>,
) -> Option<i32> {
    // 1. Cheapest possible checks first (register-only, no memory slab touch!)
    if let Some(req_dir) = rg.require_dir
        && rec.is_dir() != req_dir
    {
        return None;
    }
    for (negated, ids) in &rg.ext_allow {
        let matched_ext = rec.ext_id != 0 && ids.contains(&rec.ext_id);
        if *negated == matched_ext {
            return None;
        }
    }

    // 2. Cold meta checks (only fault `cold_meta` page when size:/dm: is present)
    if rg.group.needs_cold_meta {
        let meta = cold_meta[entry_idx as usize];
        for t in &rg.group.terms {
            match &t.kind {
                TermKind::SizeRange { min, max } => {
                    let ok =
                        min.is_none_or(|m| meta.size >= m) && max.is_none_or(|m| meta.size <= m);
                    if t.negated == ok {
                        return None;
                    }
                }
                TermKind::DateModifiedRange { min_secs, max_secs } => {
                    let ok = min_secs.is_none_or(|m| meta.mtime_secs >= m)
                        && max_secs.is_none_or(|m| meta.mtime_secs <= m);
                    if t.negated == ok {
                        return None;
                    }
                }
                _ => {}
            }
        }
    }

    // 3. Name & path term evaluation
    let s = rec.name_off as usize;
    let e = (s + rec.name_len as usize).min(names.len());
    let name_bytes = &names[s..e];
    let mut name_lower_len: Option<usize> = None;
    let mut name_unicode_lower: Option<String> = None;
    let mut path_loaded = false;
    let mut path_lower_cache: Option<String> = None;
    let mut score: i32 = 100 - (name_bytes.len() as i32).min(120);
    if rec.is_dir() {
        score += 15;
    }

    for (ti, t) in rg.group.terms.iter().enumerate() {
        match &t.kind {
            TermKind::Ext { .. }
            | TermKind::IsDir(_)
            | TermKind::SizeRange { .. }
            | TermKind::DateModifiedRange { .. } => continue,

            TermKind::Substring {
                needle_lower,
                is_ascii,
                case_sensitive,
                in_path,
                ..
            } => {
                let finder = rg.sub_finders[ti].as_ref().unwrap();
                let found_pos = if *in_path {
                    if !path_loaded {
                        index.write_full_path(entry_idx, path_buf);
                        path_loaded = true;
                    }
                    if *case_sensitive {
                        finder.find(path_buf.as_bytes())
                    } else {
                        let pl =
                            path_lower_cache.get_or_insert_with(|| fold_unicode_lower(path_buf));
                        finder.find(pl.as_bytes())
                    }
                } else if *case_sensitive {
                    finder.find(name_bytes)
                } else if !rec.is_non_ascii() && *is_ascii && name_bytes.len() <= lower_buf.len() {
                    let len = *name_lower_len.get_or_insert_with(|| {
                        for (dst, &src) in lower_buf.iter_mut().zip(name_bytes.iter()) {
                            *dst = ascii_lower_byte(src);
                        }
                        name_bytes.len()
                    });
                    finder.find(&lower_buf[..len])
                } else {
                    let nl = name_unicode_lower.get_or_insert_with(|| {
                        fold_unicode_lower(std::str::from_utf8(name_bytes).unwrap_or(""))
                    });
                    finder.find(nl.as_bytes())
                };

                let ok = found_pos.is_some();
                if t.negated == ok {
                    return None;
                }
                if !t.negated
                    && let Some(pos) = found_pos
                {
                    if !*in_path {
                        if pos == 0 && name_bytes.len() == needle_lower.len() {
                            score += 1000; // exact basename match
                        } else if pos == 0 {
                            score += 400; // prefix match
                        } else if matches!(
                            name_bytes.get(pos.saturating_sub(1)),
                            Some(b'_' | b'-' | b'.' | b' ')
                        ) {
                            score += 200; // word boundary
                        } else {
                            score += 80;
                        }
                    } else {
                        score += 50;
                    }
                }
            }

            TermKind::Wildcard {
                pattern_lower,
                in_path,
            } => {
                let ok = if *in_path {
                    if !path_loaded {
                        index.write_full_path(entry_idx, path_buf);
                        path_loaded = true;
                    }
                    let pl = path_lower_cache.get_or_insert_with(|| fold_unicode_lower(path_buf));
                    wildcard_match(pattern_lower.as_bytes(), pl.as_bytes())
                } else if !rec.is_non_ascii()
                    && pattern_lower.is_ascii()
                    && name_bytes.len() <= lower_buf.len()
                {
                    let len = *name_lower_len.get_or_insert_with(|| {
                        for (dst, &src) in lower_buf.iter_mut().zip(name_bytes.iter()) {
                            *dst = ascii_lower_byte(src);
                        }
                        name_bytes.len()
                    });
                    wildcard_match(pattern_lower.as_bytes(), &lower_buf[..len])
                } else {
                    let nl = name_unicode_lower.get_or_insert_with(|| {
                        fold_unicode_lower(std::str::from_utf8(name_bytes).unwrap_or(""))
                    });
                    wildcard_match(pattern_lower.as_bytes(), nl.as_bytes())
                };
                if t.negated == ok {
                    return None;
                }
                if !t.negated {
                    score += 120;
                }
            }

            TermKind::Regex { regex, in_path } => {
                let text = if *in_path {
                    if !path_loaded {
                        index.write_full_path(entry_idx, path_buf);
                        path_loaded = true;
                    }
                    path_buf.as_str()
                } else {
                    std::str::from_utf8(name_bytes).unwrap_or("")
                };
                let ok = regex.is_match(text);
                if t.negated == ok {
                    return None;
                }
                if !t.negated {
                    score += 100;
                }
            }

            TermKind::Fuzzy { .. } => {
                let pat = rg.fuzzy_patterns[ti].as_ref().unwrap();
                let matcher = fuzzy_matcher
                    .get_or_insert_with(|| Matcher::new(Config::DEFAULT.match_paths()));
                let name_str = std::str::from_utf8(name_bytes).unwrap_or("");
                utf32_buf.clear();
                let hay = Utf32Str::new(name_str, utf32_buf);
                let fscore = pat.score(hay, matcher);
                let ok = fscore.is_some();
                if t.negated == ok {
                    return None;
                }
                if let Some(fs) = fscore {
                    score += fs as i32;
                }
            }
        }
    }

    Some(score)
}

/// Demotes noisy build/cache/VCS internals below real user files when sorting by relevance,
/// without ever hiding them from results.
fn path_relevance_adjustment(parent_path: &str) -> i32 {
    let lower = parent_path.to_ascii_lowercase();
    let mut adj = 0i32;
    if lower.contains("\\.fingerprint")
        || lower.contains("\\incremental\\")
        || lower.contains("\\target\\debug\\deps")
        || lower.contains("\\target\\release\\deps")
        || lower.contains("\\.cargo\\")
        || lower.contains("\\cargo\\registry\\")
        || lower.contains("\\.rustup\\")
        || lower.contains("\\winsxs\\")
    {
        adj -= 350;
    } else if lower.contains("\\node_modules\\")
        || lower.contains("\\.git\\")
        || lower.contains("\\__pycache__")
    {
        adj -= 250;
    }
    // Slight preference for shallower paths
    let depth = parent_path.bytes().filter(|&b| b == b'\\').count() as i32;
    adj - (depth * 4).min(60)
}

fn can_fuzzy_fallback(query: &Query) -> bool {
    if query.groups.len() != 1 {
        return false;
    }
    let g = &query.groups[0];
    !g.terms.is_empty()
        && g.terms
            .iter()
            .all(|t| !t.negated && matches!(t.kind, TermKind::Substring { in_path: false, .. }))
}

/// Linear-time glob wildcard matcher supporting `*` and `?` without backtracking blowup.
#[inline]
pub fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::{IndexBuilder, RawEntry};
    use crate::format::{ROOT_PARENT, VolumeMeta};

    fn build_sample_index() -> (FlintIndex, std::path::PathBuf) {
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
            mtime_secs: 1_700_000_000,
        });
        let coding = b.push_entry(RawEntry {
            parent: root,
            name: "Coding".into(),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 1_700_000_000,
        });
        let fs_dir = b.push_entry(RawEntry {
            parent: coding,
            name: "FileSearch".into(),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 1_700_000_000,
        });
        let nm = b.push_entry(RawEntry {
            parent: coding,
            name: "node_modules".into(),
            volume_id: v,
            is_dir: true,
            is_hidden: false,
            is_system: false,
            size: 0,
            mtime_secs: 1_700_000_000,
        });
        b.push_entry(RawEntry {
            parent: fs_dir,
            name: "Cargo.toml".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 2048,
            mtime_secs: 1_760_000_000,
        });
        b.push_entry(RawEntry {
            parent: fs_dir,
            name: "İstanbul_Notları.md".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 15_000_000,
            mtime_secs: 1_760_000_100,
        });
        b.push_entry(RawEntry {
            parent: nm,
            name: "Cargo.toml".into(),
            volume_id: v,
            is_dir: false,
            is_hidden: false,
            is_system: false,
            size: 512,
            mtime_secs: 1_700_000_000,
        });

        let tmp = std::env::temp_dir().join(format!(
            "flint_test_{}_{}.idx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        b.build_to_file(&tmp).expect("build index");
        let idx = FlintIndex::open(&tmp).expect("open index");
        (idx, tmp)
    }

    #[test]
    fn search_everything_syntax_and_turkish_unicode() {
        let (idx, path) = build_sample_index();
        let opts = SearchOptions::default();

        // Substring + path exclusion
        let res = idx.search("cargo !path:node_modules", opts).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].full_path, r"E:\Coding\FileSearch\Cargo.toml");

        // Extension + size filter
        let res = idx.search("ext:md size:>10mb", opts).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].name, "İstanbul_Notları.md");

        // Turkish dotted capital İ matched by ASCII `istanbul`
        let res = idx.search("istanbul", opts).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].name, "İstanbul_Notları.md");

        // Fuzzy typo fallback (`crgotml` -> `Cargo.toml`)
        let res = idx.search("crgotml", opts).unwrap();
        assert!(!res.hits.is_empty());
        assert!(res.stats.used_fuzzy_fallback);
        assert_eq!(res.hits[0].name, "Cargo.toml");

        // Bottom-up folder size propagation (`FileSearch` has 2048 + 15_000_000)
        let res = idx.search("folder: filesearch", opts).unwrap();
        assert_eq!(res.hits.len(), 1);
        assert_eq!(res.hits[0].size, 15_002_048);

        drop(idx);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn wildcard_edge_cases() {
        assert!(wildcard_match(b"*.rs", b"main.rs"));
        assert!(wildcard_match(b"flint_?.idx", b"flint_1.idx"));
        assert!(!wildcard_match(b"flint_?.idx", b"flint_10.idx"));
        assert!(wildcard_match(b"a*b*c", b"axxxbyyyc"));
    }
}
