# FLINT

A native 64-bit Windows file search tool written in Rust.

FLINT reads NTFS Master File Table records directly, stores them in a memory-mapped index file, and searches filenames in parallel across CPU cores. It ships as a Direct2D desktop app (`flint.exe`), a command-line tool (`fl.exe`), and an optional local Windows service (`flint-svc.exe`).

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

Tested on Windows 11 with a Ryzen 5 5600 (6 cores / 12 threads), 16 GB RAM, and three fixed NTFS volumes (`C:`, `D:`, `E:`) totaling **2,956,033 files and folders**.

| Operation | Result |
|---|---|
| Full NTFS MFT scan (`C:`, `D:`, `E:`) | 3.74 s scan, 1.66 s index build |
| Index file size (`flint.idx`) | 170.34 MB (16-entry trigram filter blocks) |
| Index open (`mmap`) | 0.43 ms |
| Exact filename query (`Everything.exe`) | 3.13 ms (95.6% blocks skipped, 3.0 MB private RAM) |
| Multi-match query (`Cargo.toml`, 2,364 matches) | 4.46 ms (89.8% blocks skipped, 3.1 MB private RAM) |
| Fuzzy fallback query (`evrythg`, 284 matches) | 25.8 to 37.5 ms (3.4 to 4.2 MB private RAM) |
| Desktop UI private RAM (Direct2D software, 2.95M index) | 14.0 MB compact, 25.0 MB table with preview |
| Background service private RAM (after full scan) | 3.73 MB (0.32 MB working set) |
| Release binary sizes (x64) | `flint.exe` 1.66 MB, `fl.exe` 1.55 MB, `flint-svc.exe` 0.30 MB |

Working set trims when the desktop window hides to the system tray. All numbers above come from release builds running on the drives listed above.

## Desktop App (`flint.exe`)

- Direct2D and DirectWrite rendering with system dark and light themes and per-monitor DPI scaling.
- Native Windows shell icons via `SHGetFileInfoW` (`SHGFI_USEFILEATTRIBUTES`).
- Compact launcher and table views with resizable columns, clickable sort headers, and a draggable scrollbar.
- Side preview pane (`Ctrl+P`) for text/code (line-numbered), images (via WIC), and file or folder metadata.
- Live NTFS USN Journal updates that preserve scroll position and selection.
- Multi-select (`Ctrl+Click`, `Shift+Click`, `Shift+Arrow`), Recycle Bin delete with confirmation, inline rename (`F2`), Open in Terminal, CSV/TXT export (`Ctrl+S`), bookmarks (`Ctrl+D`), recent queries, and configurable global shortcut.
- Settings menu (`Ctrl+,`) for theme, shortcut, reindexing, service control, and GitHub release updates.

| Shortcut | Action |
|---|---|
| `Alt+Space` | Show or hide window (configurable) |
| `Tab` / `F11` | Switch compact and table views |
| `Ctrl+P` | Toggle preview pane |
| `Up` / `Down` / `PgUp` / `PgDn` | Move selection (`Shift` extends selection) |
| `Enter` | Open selected item |
| `Ctrl+Enter` | Reveal in File Explorer |
| `F2` | Rename selected item |
| `Delete` | Move selected items to Recycle Bin (when query is empty) |
| `Ctrl+C` | Copy selected path(s) (when no search text is selected) |
| `Ctrl+D` | Bookmark or unbookmark current query |
| `Ctrl+S` | Export results to CSV or TXT |
| `Ctrl+R` | Rebuild index in background |
| `Ctrl+,` | Open settings menu |
| `Esc` | Clear query, cancel rename, or hide to system tray |

Startup flags: `--query <text>`, `--table`, `--preview`, `--theme system|dark|light`, `--index <path>`.

## CLI (`fl.exe`)

```powershell
fl index                           # scan fixed NTFS drives (admin or flint-svc)
fl index E:\Coding C:\Users        # scan specific paths with Win32 parallel walker
fl "cargo toml !target" --stats    # AND terms, negation, timing and RAM stats
fl "ext:rs;toml size:>10kb" -n 20  # extension and size filters
fl "dm:today path:coding *.rs"     # date, path, and wildcard filters
fl "regex:^flint\.(rs|toml)$"      # regex match
fl "istanbul"                      # Unicode-aware case folding
fl "evrythg"                       # automatic fuzzy fallback on zero exact hits
fl stats                           # print index metadata
fl bench --count 3184728           # synthetic benchmark
fl service install|status|uninstall
fl update --check                  # check GitHub Releases over HTTPS
fl update                          # download, verify SHA-256, and replace binaries
```

## Architecture

- `crates/flint-core` — 64-byte-aligned memory-mapped `flint.idx` format, 16-entry 256-bit trigram Bloom filters, query parser and parallel matcher, live delta overlay.
- `crates/flint-ntfs` — NTFS MFT enumeration (`FSCTL_ENUM_USN_DATA`), live USN Journal reader (`OpenFileById`), Win32 directory walker (`FindFirstFileExW`), Windows Service Control Manager client, working-set trimmer.
- `crates/flint-svc` — Local-only privileged indexing service on `\\.\pipe\FlintIndexPipe` with an explicit SDDL DACL and client write-permission checks via `ImpersonateNamedPipeClient`. No network sockets.
- `crates/flint-updater` — GitHub Releases updater using Windows WinHTTP over HTTPS with a GitHub host allowlist, SHA-256 verification against `SHA256SUMS.txt`, and atomic executable replacement.
- `crates/flint-cli` — Command-line interface (`fl.exe`).
- `crates/flint-ui` — Native Win32/Direct2D/DirectWrite desktop interface (`flint.exe`) with shell icons, WIC image preview, bookmarks, and persistent configuration (`%LOCALAPPDATA%\Flint\flint.cfg`).

## Build from Source

Requires Rust (edition 2024) on Windows 10 or 11 (x64):

```powershell
cargo test --workspace
cargo build --release --workspace
```

## License

[MIT](LICENSE)
