<div align="center">

# FLINT

A native 64-bit Windows file search tool written in Rust.

[![Latest Release](https://img.shields.io/github/v/release/thinkfastdev/flint?style=flat-square&color=2b6cb0)](https://github.com/thinkfastdev/flint/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-555555?style=flat-square)](LICENSE)
![Platform: Windows x64](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-555555?style=flat-square)
![Rust 2024](https://img.shields.io/badge/rust-edition%202024-555555?style=flat-square)

</div>

FLINT reads raw NTFS `$MFT` records directly (real file sizes, modification timestamps, and folder sizes), stores them in a 64-byte-aligned memory-mapped index (`flint.idx`), and searches filenames in parallel across CPU cores. It ships as a Direct2D desktop app (`flint.exe`), a command-line tool with an MCP stdio server (`fl.exe`), and an optional local Windows service (`flint-svc.exe`).

![FLINT table view with code preview (dark theme)](docs/flint-table-dark.png)

## Install

Download from [GitHub Releases](https://github.com/thinkfastdev/flint/releases/latest).

| Method | File | Notes |
|---|---|---|
| Setup installer | `FLINT-v*-x64-Setup.exe` | Installs binaries, adds `fl` to `PATH`, creates Start Menu shortcuts, optional NTFS service |
| Portable ZIP | `flint-v*-x86_64-windows.zip` | Extract and run `flint.exe`, or run `install.cmd` for a per-user install |
| Checksums | `SHA256SUMS.txt` | Verify any downloaded file with `Get-FileHash <file> -Algorithm SHA256` |

Existing installations update directly over HTTPS with mandatory SHA-256 verification via `fl update` or **Settings → Check for Updates**.

## Views

| Compact launcher (dark) | Table and preview (light) |
|---|---|
| ![FLINT compact view](docs/flint-compact.png) | ![FLINT table view light theme](docs/flint-table-light.png) |

## Measured Results (`v0.4.1`)

Measured on Windows 11, Ryzen 5 5600 (6 cores / 12 threads), 16 GB RAM, three fixed NTFS volumes (`C:`, `D:`, `E:`) totaling **3,001,925 entries** (`C:` 1,936,079 / `D:` 253,254 / `E:` 812,592).

### Search & Indexing

| Operation | Time | Block Skip | Private RAM | Working Set |
|---|---:|---:|---:|---:|
| Raw NTFS `$MFT` scan + build (`flint-svc`, 3.00M entries) | 15.6 s scan + 3.1 s build | — | — | — |
| Index open (`mmap`) | 0.43 ms | — | — | — |
| Filename (`Cargo.toml`, 2,366 matches) | 5.18 ms | 90.0% | 3.1 MB | 60.9 MB |
| Size filter (`size:>500mb`, 1,048 matches) | 5.79 ms | 0.0% | 3.1 MB | 57.9 MB |
| Largest files (`file: size:>1gb --sort size --desc`, 107 matches) | 7.76 ms | 0.0% | 3.1 MB | 100.1 MB |
| Path filter (`path:FileSearch\crates`, 48 matches) | 8.59 ms | 98.5% | 3.6 MB | 93.5 MB |
| Date + extension (`dm:today ext:rs`, 150 matches, local TZ) | 4.88 ms | 61.5% | 3.2 MB | 65.0 MB |
| Inline content (`ext:rs path:FileSearch\crates content:apply_usa_fixup`) | 1.05 ms (27 files) | — | — | — |
| Fuzzy fallback (`evrythg`, 288 matches) | 26.04 ms | 0.0% | 4.7 MB | 136.9 MB |

### Memory, Index & Binary Sizes

| Component | Private RAM | Working Set | Disk Size |
|---|---:|---:|---:|
| `flint.exe` — Compact view (3.00M index) | 14.45 MB | 117.80 MB | 1.72 MB |
| `flint.exe` — Table + Preview (3.00M index) | 22.46 MB | 123.58 MB | 1.72 MB |
| `flint.exe` — Idle in system tray (framebuffers released) | 19.67 MB | 3.27 MB | 1.72 MB |
| `flint-svc.exe` — Idle after full `$MFT` scan | 5.02 MB | 0.30 MB | 0.30 MB |
| `fl.exe` — CLI + stdio MCP server | 3.1–4.7 MB | 57.9–136.9 MB | 1.63 MB |
| `flint.idx` — 3,001,925 entries (187,621 blocks, 3,363 exts) | — | — | 173.06 MB (60.4 B/entry) |

All measurements come from release builds on the live drives listed above. Tray idle working set and service idle memory were recorded with `K32GetProcessMemoryInfo` / `Get-Process` immediately after trimming working sets.

## Query Syntax

| Filter | Example | Behavior |
|---|---|---|
| AND terms | `cargo toml` | Matches entries containing every term |
| OR / Negation | `ext:rs \| ext:toml !target` | Matches either branch; `!` excludes a term |
| Phrase / Wildcard | `"App Launcher" *.rs` | Exact phrase with spaces; `*` and `?` wildcards |
| Extension | `ext:rs;toml;md` | Matches one or more extensions (case-insensitive) |
| Type | `file:` / `folder:` | Restricts to files or folders |
| Path | `path:FileSearch\crates` | Matches full path using parallel descendant bitset |
| Size | `size:>10mb`, `size:100kb..5mb`, `size:empty` | Uses real `$MFT` sizes and bottom-up folder sizes |
| Modified date | `dm:today`, `dm:yesterday`, `dm:last7d`, `dm:2026-01-01..2026-12-31` | Aligned to local Windows timezone; invalid dates error cleanly |
| Case-sensitive | `case:README` | Exact casing match |
| Regex | `regex:^flint\.(rs\|toml)$` | Linear-time regex (`re:` alias) |
| File content | `ext:rs path:src content:main` | Parallel `memmem` line search inside matched files (8 MiB cap, binary skip) |
| Fuzzy | `~flsrch` | Explicit fuzzy ranking (also runs automatically on zero exact hits) |

Unicode case folding (including Turkish `İ → i`) works across filename, extension, and content search.

## Desktop App (`flint.exe`)

- Direct2D and DirectWrite rendering with system dark/light theme support and per-monitor DPI scaling.
- Real Windows shell icons (`SHGetFileInfoW` with `SHGFI_USEFILEATTRIBUTES`), cached as D2D bitmaps.
- Compact launcher and full table views with resizable columns, clickable sort headers, and a draggable scrollbar.
- Side preview pane (`Ctrl+P`) for line-numbered text/code, WIC images (scaled down to 1280 px max), and file or folder metadata.
- Live NTFS USN Journal updates that preserve scroll position and selection.
- Multi-select (`Ctrl+Click`, `Shift+Click`, `Shift+Arrow`), Recycle Bin delete with confirmation, inline rename (`F2`), Open in Terminal, Windows Properties (`Alt+Enter`), CSV/TXT export (`Ctrl+S`), bookmarks (`Ctrl+D`), recent queries, local frecency ranking, and configurable global shortcut.
- Releases Direct2D framebuffers when hidden to the system tray and recreates them when reopened.
- Starts with Windows in the system tray by default (`HKCU\...\Run\FLINT` with `--tray`); toggle anytime under **Settings → Start with Windows**.
- Settings menu (`Ctrl+,`) for startup launch, theme, global shortcut, reindexing, service control, and GitHub release updates.

### Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Alt+Space` | Show or hide window (configurable) |
| `Tab` / `F11` | Switch compact and table views |
| `Ctrl+P` | Toggle preview pane |
| `Up` / `Down` / `PgUp` / `PgDn` | Move selection (`Shift` extends selection) |
| `Enter` | Open selected item |
| `Ctrl+Enter` | Reveal in File Explorer |
| `Alt+Enter` | Open Windows Properties dialog |
| `Ctrl+A` / `Ctrl+Backspace` | Select all / delete previous word in search box |
| `F2` | Rename selected item |
| `Delete` | Move selected items to Recycle Bin (when query is empty) |
| `Ctrl+C` / `Ctrl+Shift+C` | Copy selected path(s) / copy parent folder |
| `Ctrl+D` | Bookmark or unbookmark current query |
| `Ctrl+S` | Export results to CSV or TXT |
| `Ctrl+R` / `F5` | Rebuild index in background |
| `Ctrl+,` | Open settings menu |
| `Esc` | Clear query, cancel rename, or hide to system tray |

Startup flags: `--tray`, `--query <text>`, `--table`, `--preview`, `--theme system|dark|light`, `--index <path>`.

## CLI (`fl.exe`)

```powershell
fl index                                  # raw NTFS $MFT scan (admin or flint-svc)
fl index E:\Coding C:\Users               # scan specific paths with parallel Win32 walker
fl "cargo toml !target" --stats           # AND terms, negation, timing and RAM stats
fl "ext:rs;toml size:>10kb" -n 20         # extension and size filters
fl "file: size:>1gb" --sort size --desc   # largest files using real $MFT sizes
fl "dm:today ext:rs"                      # local-timezone date and extension filter
fl "dm:2026-01-01..2026-12-31 *.rs"       # explicit date range and wildcard
fl "regex:^flint\.(rs|toml)$"             # linear-time regex
fl "ext:rs path:src content:main"         # parallel text search inside matched files
fl "istanbul"                             # Unicode-aware case folding
fl "evrythg"                              # automatic fuzzy fallback on zero exact hits
fl stats                                  # print index metadata
fl bench --count 3184728                  # synthetic benchmark
fl mcp                                    # stdio MCP server
fl service install|status|uninstall       # manage local NTFS indexing service
fl update --check                         # check GitHub Releases over HTTPS
fl update                                 # download, verify SHA-256, and replace binaries
```

Common options: `-n, --limit <N>` (default `50`, `0` = all), `--sort score|name|path|size|dm`, `--asc|--desc`, `--fuzzy`, `--no-fuzzy`, `--json`, `--stats`, `--index <path>`.

## MCP Server (`fl mcp`)

Add to any MCP client configuration to expose the local index over stdio JSON-RPC 2.0:

```json
{
  "mcpServers": {
    "flint": {
      "command": "fl.exe",
      "args": ["mcp"]
    }
  }
}
```

| Tool | Arguments | Purpose |
|---|---|---|
| `search_files` | `query`, `limit` (1–200), `sort` (`score\|name\|path\|size\|dm`), `order` (`asc\|desc`) | Filename and metadata search |
| `search_content` | `file_query`, `text`, `limit` (1–200) | Line-level text search inside matched files |

Supports `initialize`, `ping`, `tools/list`, and `tools/call` using a strict recursive-descent JSON parser with `\uXXXX` and UTF-16 surrogate pair decoding.

## Workspace

| Crate | Responsibility |
|---|---|
| `crates/flint-core` | 64-byte-aligned memory-mapped `flint.idx` format, 16-entry 256-bit trigram filters, parallel path descendant bitset, query parser with local timezone support, content searcher, live delta overlay |
| `crates/flint-ntfs` | Raw NTFS `$MFT` parser (real sizes and timestamps with `FSCTL_ENUM_USN_DATA` fallback), live USN Journal reader (`OpenFileById`), Win32 directory walker, SCM client, local timezone helper, working-set trimmer |
| `crates/flint-svc` | Local-only privileged indexing service on `\\.\pipe\FlintIndexPipe` with SDDL DACL, reparse-point/junction rejection, and `ImpersonateNamedPipeClient` write checks; zero network sockets |
| `crates/flint-updater` | HTTPS-only GitHub Releases updater (WinHTTP + host allowlist), shared recursive-descent JSON parser, pure Rust SHA-256 verification against `SHA256SUMS.txt`, atomic `.exe` replacement |
| `crates/flint-cli` | Command-line interface and stdio MCP server (`fl.exe`) |
| `crates/flint-ui` | Native Win32/Direct2D/DirectWrite desktop app (`flint.exe`) split into `main.rs`, `draw.rs`, `menus.rs`, `actions.rs`, `config.rs`, `icons.rs`, `preview.rs`, and `theme.rs` |

## Build from Source

Requires Rust (edition 2024) on Windows 10 or 11 (x64):

```powershell
cargo test --workspace
cargo build --release --workspace
```

## License

[MIT](LICENSE)
