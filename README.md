# FLINT (`fl` / `flint`)

> **Strike once. Find anything.**

Ultra-low-RAM, 64-bit native Windows file search engine built in Rust. Zero Electron, zero WebView2, zero bloat.

---

## Real Benchmarks (Measured on 2.95M Real NTFS Files · `C:` + `D:` + `E:`)

| Metric | Everything 1.4 (x86) | FLINT v0.1.0 (x64 Rust) |
|---|---:|---:|
| **Idle / Open Private RAM** | `216.4 MB` (`~230 MB` total) | **`3.0 – 4.0 MB` Private** (`< 1 MB` WS after tray trim) |
| **Full NTFS MFT Scan (`C: D: E:`)** | ~2–5 s | **`3.74 s` scan + `1.66 s` build** (`170.3 MB` `flint.idx`) |
| **Zero-copy Index Open** | ~500–1500 ms | **`0.43 ms`** (`mmap`) |
| **`Everything.exe` (2.95M files)** | ~5–20 ms | **`3.13 ms`** (`95.6%` blocks skipped) |
| **`Cargo.toml` (2,364 matches)** | ~5–20 ms | **`4.46 ms`** (real project files ranked above `.cargo\registry`) |
| **Typo-tolerant Fuzzy (`evrythg`)** | Not supported | **`25.8 – 37.5 ms`** (automatic `nucleo` fallback) |
| **Binary Size** | `1.78 MB` (32-bit) | **`1.57 MB`** (`flint.exe` x64) · **`1.60 MB`** (`fl.exe`) · **`296 KB`** (`flint-svc.exe`) |

---

## Install (Windows 10/11 · 64-bit)

Download the latest release from **[GitHub Releases](https://github.com/thinkfastdev/flint/releases/latest)**:

### Option 1 — Easy Windows Installer (Recommended)
Download and run **`FLINT-v*-x64-Setup.exe`**.
It installs `flint.exe`, `fl.exe`, and `flint-svc.exe`, adds `fl` to `PATH`, creates Start Menu shortcuts, and optionally enables:
- **FLINT NTFS Index Service** (instant full-drive MFT indexing with no UAC prompts)
- **Start with Windows**

### Option 2 — Portable ZIP (No Installer Needed)
Download and extract **`flint-v*-x86_64-windows.zip`**:
- Run `flint.exe` directly for portable use, **or**
- Double-click **`install.cmd`** to install to your user folder, add `fl` to `PATH`, and add a Start Menu shortcut.

### Option 3 — PowerShell One-Liner (Inside Extracted Folder)
```powershell
.\install.ps1 -AutoStart              # standard user install
.\install.ps1 -WithService -AutoStart # admin install with NTFS service
```

---

## Usage

### GUI (`flint.exe`)
- **`Alt+Space`** — Global toggle from anywhere in Windows
- **`Tab`** or **`F11`** — Switch between **Compact Quick-Launcher** and **Full Sortable Table**
- **`Up` / `Down` / `PgUp` / `PgDn`** — Navigate results
- **`Enter`** — Open selected file or folder
- **`Ctrl+Enter`** — Reveal in Windows Explorer
- **`Ctrl+C`** — Copy full path (when no search text is selected)
- **Right-click any row** — Open, Reveal, Copy Full Path / Filename / Parent Folder
- **`Ctrl+R`** — Re-index drives in background
- **`Esc`** — Clear query, or hide to system tray & trim Working Set RAM

Optional flags: `flint.exe --query "ext:rs" --table --theme light|dark`

### CLI (`fl.exe`)
```powershell
fl index                           # full parallel NTFS MFT scan (admin or flint-svc)
fl index E:\Coding C:\Users        # fast parallel walker for specific folders
fl "cargo toml !target" --stats    # AND + negation + timing/RAM stats
fl "ext:rs;toml size:>10kb" -n 20  # extension + size filter
fl "istanbul"                      # Turkish Unicode-aware folding (İ -> i)
fl "evrythg"                       # automatic fuzzy typo fallback
fl "regex:^flint\.(rs|toml)$"      # linear-time regex
fl stats                           # inspect flint.idx metadata
fl bench --count 3184728           # benchmark latency & RAM
fl service install|status|uninstall
fl update --check                  # check GitHub Releases (WinHTTP TLS 1.3)
fl update                          # download, verify SHA-256 & atomically self-update
```

---

## Workspace Architecture
- `crates/flint-core` — 64-byte-aligned zero-copy SoA `flint.idx` (16-entry 256-bit trigram Bloom blocks), Everything-compatible + fuzzy query engine, Turkish/Unicode folding, ancestor relevance ranking, live delta overlay.
- `crates/flint-ntfs` — Parallel Win32 NTFS MFT (`FSCTL_ENUM_USN_DATA`), zero-RAM `OpenFileById` live USN Journal reader, fast `FindFirstFileExW(LARGE_FETCH)` walker, native Win32 SCM service manager, and working-set RAM trimmer.
- `crates/flint-svc` — Minimal read-only privileged NTFS helper (~296 KB, `< 4 MB` RAM) with a strictly local SDDL-protected Named Pipe (`\\.\pipe\FlintIndexPipe`) and `ImpersonateNamedPipeClient` write checks. Zero HTTP/FTP/ETP servers.
- `crates/flint-updater` — Zero-dependency GitHub Releases updater (native WinHTTP HTTPS + host allowlist + pure safe Rust SHA-256 verification against `SHA256SUMS.txt` + atomic `.exe` self-swap).
- `crates/flint-cli` (`fl.exe`) — Instant CLI.
- `crates/flint-ui` (`flint.exe`) — Native Win32/DWM dual-mode UI, automatic Windows 11 Light/Dark theme, Per-Monitor DPI v2, procedural Ember icon, matched-substring highlighting, live USN background updates.

## Build from Source
```powershell
cargo build --release --workspace
cargo test --workspace
```

## License
[MIT](LICENSE)
