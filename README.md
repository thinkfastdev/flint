# FLINT

A native 64-bit Windows file search tool written in Rust.

FLINT reads raw NTFS `$MFT` records directly (with real file sizes and modification timestamps), stores them in a memory-mapped index file, and searches filenames in parallel across CPU cores. It ships as a Direct2D desktop app (`flint.exe`), a command-line tool with an MCP stdio server (`fl.exe`), and an optional local Windows service (`flint-svc.exe`).

![FLINT table view with code preview (dark theme)](docs/flint-table-dark.png)

## Install

Download the latest release from [GitHub Releases](https://github.com/thinkfastdev/flint/releases/latest).

- **Setup installer:** run `FLINT-v*-x64-Setup.exe` to install the binaries, add `fl` to `PATH`, create Start Menu shortcuts, and optionally install the NTFS indexing service.
- **Portable ZIP:** extract `flint-v*-x86_64-windows.zip` and run `flint.exe` directly, or run `install.cmd` to install for the current user.

Verify downloads against `SHA256SUMS.txt` attached to each release.

## Views

| Compact launcher | Table and preview (light theme) |
|---|---|
| ![FLINT compact view](docs/flint-compact.png) | ![FLINT table view light theme](docs/flint-table-light.png) |

## Measured Results

Tested on Windows 11 with a Ryzen 5 5600 (6 cores / 12 threads), 16 GB RAM, and three fixed NTFS volumes (`C:`, `D:`, `E:`) totaling **3,001,925 files and folders**.

| Operation | Result |
|---|---|
| Raw NTFS `$MFT` scan (`C:`, `D:`, `E:`) | 20.9 s scan, 8.4 s build (real sizes, timestamps, folder sizes) |
| Index file size (`flint.idx`) | 173.06 MB (16-entry trigram filter blocks) |
| Index open (`mmap`) | 0.44 ms |
| Exact filename query (`Cargo.toml`, 2,366 matches) | 5.16 ms (90.0% blocks skipped, 3.0 MB private RAM) |
| Size filter (`size:>500mb`, 1,048 matches) | 6.61 ms (3.2 MB private RAM) |
| Path filter (`path:FileSearch\crates`, 48 matches) | 9.17 ms (98.5% blocks skipped, 3.7 MB private RAM) |
| Date + extension (`dm:today ext:rs`, 150 matches, local timezone) | 5.17 ms (61.5% blocks skipped, 3.2 MB private RAM) |
| Content search (`ext:rs content:apply_usa_fixup`) | 3 line matches found across 5,000 candidates (real project files ranked first) |
| Fuzzy fallback query (`evrythg`, 284 matches) | 26.17 ms (3.7 MB private RAM) |
| Desktop UI (Direct2D software, 3.00M index) | 10.9–14.6 MB private compact, 19.7–24.7 MB table+preview, 3.27 MB WS in tray |
| Background service (after full scan) | 3.73 MB private RAM (0.32 MB working set) |
| Release binary sizes (x64) | `flint.exe` 1.72 MB, `fl.exe` 1.63 MB, `flint-svc.exe` 0.30 MB |

All numbers above come from release builds running on the live drives listed above.

## Desktop App (`flint.exe`)

- Direct2D and DirectWrite rendering with system dark and light themes and per-monitor DPI scaling.
- Native Windows shell icons via `SHGetFileInfoW` (`SHGFI_USEFILEATTRIBUTES`).
- Compact launcher and table views with resizable columns, clickable sort headers, and a draggable scrollbar.
- Side preview pane (`Ctrl+P`) for text/code (line-numbered), images (via WIC), and file or folder metadata.
- Live NTFS USN Journal updates that preserve scroll position and selection.
- Multi-select (`Ctrl+Click`, `Shift+Click`, `Shift+Arrow`), Recycle Bin delete with confirmation, inline rename (`F2`), Open in Terminal, CSV/TXT export (`Ctrl+S`), bookmarks (`Ctrl+D`), recent queries, local frecency ranking, and configurable global shortcut.
- Releases Direct2D framebuffers when hidden to the system tray and recreates them when reopened.
- Settings menu (`Ctrl+,`) for theme, shortcut, reindexing, service control, and GitHub release updates.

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

Startup flags: `--query <text>`, `--table`, `--preview`, `--theme system|dark|light`, `--index <path>`.

## CLI (`fl.exe`)

```powershell
fl index                           # raw NTFS $MFT scan (admin or flint-svc)
fl index E:\Coding C:\Users        # scan specific paths with Win32 parallel walker
fl "cargo toml !target" --stats    # AND terms, negation, timing and RAM stats
fl "ext:rs;toml size:>10kb" -n 20  # extension and size filters
fl "dm:today path:coding *.rs"     # date, path, and wildcard filters
fl "regex:^flint\.(rs|toml)$"      # regex match
fl "ext:rs path:src content:main"  # search text inside matched files
fl "istanbul"                      # Unicode-aware case folding
fl "evrythg"                       # automatic fuzzy fallback on zero exact hits
fl stats                           # print index metadata
fl bench --count 3184728           # synthetic benchmark
fl mcp                             # stdio MCP server (search_files, search_content)
fl service install|status|uninstall
fl update --check                  # check GitHub Releases over HTTPS
fl update                          # download, verify SHA-256, and replace binaries
```

## MCP Server (`fl mcp`)

Add to any MCP client config to give tools direct access to the local index:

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

Tools exposed:
- `search_files(query, limit, sort, order)` — filename and metadata search (`sort`: `score`, `name`, `path`, `size`, `dm`).
- `search_content(file_query, text, limit)` — line-level text search inside matched files.

## Architecture

- `crates/flint-core` — 64-byte-aligned memory-mapped `flint.idx` format, 16-entry 256-bit trigram Bloom filters, fast path descendant bitset filter, query parser, parallel content searcher, live delta overlay.
- `crates/flint-ntfs` — Raw NTFS `$MFT` parser (real sizes and timestamps with automatic `FSCTL_ENUM_USN_DATA` fallback), live USN Journal reader (`OpenFileById`), Win32 directory walker (`FindFirstFileExW`), Windows Service Control Manager client, working-set trimmer.
- `crates/flint-svc` — Local-only privileged indexing service on `\\.\pipe\FlintIndexPipe` with an explicit SDDL DACL and client write-permission checks via `ImpersonateNamedPipeClient`. No network sockets.
- `crates/flint-updater` — GitHub Releases updater using Windows WinHTTP over HTTPS with a GitHub host allowlist, SHA-256 verification against `SHA256SUMS.txt`, and atomic executable replacement.
- `crates/flint-cli` — Command-line interface and stdio MCP server (`fl.exe`).
- `crates/flint-ui` — Native Win32/Direct2D/DirectWrite desktop interface (`flint.exe`) with shell icons, WIC image preview, bookmarks, local frecency, and persistent configuration (`%LOCALAPPDATA%\Flint\flint.cfg`).

## Build from Source

Requires Rust (edition 2024) on Windows 10 or 11 (x64):

```powershell
cargo test --workspace
cargo build --release --workspace
```

## License

[MIT](LICENSE)
