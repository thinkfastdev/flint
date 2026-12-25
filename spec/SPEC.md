# FLINT Specification (`fl` / `flint`)

> Strike once. Find anything.

## Core Mission
Instant whole-system file search for Windows with:
1. **Ultra-low background RAM**: `< 15 MB` Private Working Set when idle in background/tray (vs ~230 MB in Everything 1.4).
2. **Sub-2ms queries on 3M+ files**: Zero-copy memory-mapped SoA index (`flint.idx`), 256-bit block trigram Bloom filter (AVX2/SIMD), parallel Rayon execution across all logical cores.
3. **Full Windows NTFS support**: Parallel MFT (`FSCTL_ENUM_USN_DATA`) scan + live USN Journal (`FSCTL_READ_USN_JOURNAL`) monitoring via a minimal read-only Windows Service (`flint-svc`), plus fast `FindFirstFileExW(LARGE_FETCH)` fallback when non-elevated or on non-NTFS paths.
4. **Dual-mode native UI (`flint`)**: Instant Quick-Launcher popup (`Alt+Space`) that expands with one key (`Tab` / `Ctrl+E`) into a full detailed table view. Pure Win32 + Direct2D/DirectWrite — zero Electron/WebView2.

## Query Syntax (Everything-compatible + Fuzzy)
Multiple space-separated terms are ANDed together unless joined by `|` (OR).

- **Plain substring** (case-insensitive by default): `cargo toml`
- **Quoted phrase**: `"program files"`
- **Negation (NOT)**: `!node_modules`, `!ext:dll`
- **OR operator**: `ext:rs | ext:toml`, `foo|bar`
- **Wildcards**: `*.rs`, `flint_?.idx`
- **Extension filter**: `ext:rs`, `ext:rs;toml;md`
- **Path filter**: `path:coding`, or any term containing `\` or `/` matches full path
- **Type filter**: `file:` (files only), `folder:` / `dir:` (folders only)
- **Size filter**: `size:>10mb`, `size:<100kb`, `size:1mb..50mb`, `size:empty`
- **Date modified filter**: `dm:today`, `dm:yesterday`, `dm:thisweek`, `dm:last7d`, `dm:>2026-01-01`
- **Regex**: `regex:^flint.*\.rs$`
- **Case sensitive**: `case:README`
- **Fuzzy mode**: `~flsrc` or automatic fuzzy fallback when exact query yields 0 results

## CLI (`fl`)
- `fl <query>` — search the default index (`%LOCALAPPDATA%\Flint\flint.idx`)
  - `-n, --limit <N>` (default 50, `0` = unlimited)
  - `--json` — NDJSON output
  - `--stats` — print elapsed microseconds, scanned blocks, matched count
  - `--fuzzy` — force fuzzy ranking mode
  - `--sort <name|path|size|dm|score>` and `--asc` / `--desc`
  - `--index <path>` — override index file path
- `fl index [drives-or-paths...]` — build `flint.idx` (uses NTFS MFT if elevated/service available, otherwise parallel `FindFirstFileExW` walker)
- `fl bench [--count 3184728]` — build a realistic benchmark index and measure cold-open latency, query latency (p50/p99), index size, and Private Working Set RAM
- `fl stats` — print index metadata (entries, blocks, volumes, disk size)

## Out of Scope for v1 (Ponytail Discipline)
- Built-in HTTP, FTP, or ETP servers (security surface + YAGNI)
- 40-language translation files
- Built-in batch file renamer or cloud/LLM chat integration
- 32-bit x86 builds (strictly 64-bit `x86_64`)
