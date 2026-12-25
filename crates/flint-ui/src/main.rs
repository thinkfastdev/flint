//! `flint` — Native 64-bit Windows 11 dual-mode file search UI.
//!
//! Design goals:
//! - Dual mode in one window: Compact Quick-Launcher (`Alt+Space`) <-> Full Table (`Tab`).
//! - Ultra-low idle RAM: hides to system tray and calls `trim_working_set()` (< 10 MB RAM).
//! - Sub-2ms live search on 3M+ files via zero-copy `flint.idx` mmap.
//! - Zero Electron, zero WebView2, zero pop-up nag modals.

#![windows_subsystem = "windows"]

mod actions;
mod theme;

use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use flint_core::format::{extract_extension, fold_unicode_lower};
use flint_core::{
    DeltaEntry, FlintIndex, SearchHit, SearchOptions, SearchStats, SortField, SortOrder,
};
use flint_ntfs::build_index_for_targets;
use flint_ntfs::memory::{current_process_memory, trim_working_set};
use flint_ntfs::ntfs::UsnEvent;
use flint_ntfs::open_usn_readers;
use flint_updater::{
    ReleaseInfo, UpdateCheck, check_for_update, cleanup_old_binary, download_and_install,
    resolve_repo,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetTextExtentPoint32W, HDC,
    HFONT, InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, Rectangle, RoundRect, SRCCOPY,
    SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MOD_ALT, MOD_NOREPEAT, RegisterHotKey, SetFocus, UnregisterHotKey, VK_CONTROL,
    VK_DOWN, VK_ESCAPE, VK_F11, VK_NEXT, VK_PRIOR, VK_RETURN, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA,
    GWLP_WNDPROC, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, HICON, HMENU, ICON_BIG, ICON_SMALL, IDC_ARROW,
    LoadCursorW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, SWP_NOZORDER, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT,
    WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use actions::{
    add_tray_icon, apply_windows11_chrome, copy_to_clipboard, create_flint_icon, open_path,
    remove_tray_icon, reveal_in_explorer, wide_null,
};
use theme::{Theme, dpi_scale, format_bytes, format_count, format_local_date};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const WM_TRAY: u32 = WM_APP + 1;
const WM_INDEX_READY: u32 = WM_APP + 2;
const WM_UPDATE_READY: u32 = WM_APP + 3;
const WM_USN_DELTA: u32 = WM_APP + 4;
const HOTKEY_ID: i32 = 0xF117;
const EDIT_ID: usize = 1001;
const EM_SETCUEBANNER: u32 = 0x1501;

const MENU_OPEN: usize = 2001;
const MENU_TOGGLE_MODE: usize = 2002;
const MENU_REINDEX: usize = 2003;
const MENU_CHECK_UPDATE: usize = 2004;
const MENU_INSTALL_UPDATE: usize = 2005;
const MENU_EXIT: usize = 2006;
const CTX_OPEN: usize = 3001;
const CTX_REVEAL: usize = 3002;
const CTX_COPY_PATH: usize = 3003;
const CTX_COPY_NAME: usize = 3004;
const CTX_COPY_PARENT: usize = 3005;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Compact,
    Table,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterPreset {
    All,
    Files,
    Folders,
    Code,
    Docs,
}

impl FilterPreset {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Files,
        Self::Folders,
        Self::Code,
        Self::Docs,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Files => "Files",
            Self::Folders => "Folders",
            Self::Code => "Code",
            Self::Docs => "Docs",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Files => "file: ",
            Self::Folders => "folder: ",
            Self::Code => "ext:rs;ts;tsx;js;py;c;cpp;h;go;toml;json;yaml;md ",
            Self::Docs => "ext:pdf;docx;doc;xlsx;pptx;txt;md ",
        }
    }
}

enum UpdateJobResult {
    Checked(Result<UpdateCheck, String>),
    Installed(Result<String, String>),
}

struct AppState {
    hwnd: HWND,
    edit_hwnd: HWND,
    orig_edit_proc: isize,
    dpi: u32,
    theme: Theme,
    mode: ViewMode,
    preset: FilterPreset,
    sort_by: SortField,
    sort_order: SortOrder,
    visible: bool,
    indexing: bool,
    status_notice: Option<String>,
    index_path: PathBuf,
    index: Option<FlintIndex>,
    pending_index: Arc<Mutex<Option<Result<PathBuf, String>>>>,
    pending_update: Arc<Mutex<Option<UpdateJobResult>>>,
    pending_usn: Arc<Mutex<Vec<UsnEvent>>>,
    usn_stop: Arc<AtomicBool>,
    available_release: Option<ReleaseInfo>,
    query: String,
    highlight_terms: Vec<String>,
    hits: Vec<SearchHit>,
    stats: SearchStats,
    selected: usize,
    hovered_row: Option<usize>,
    scroll: usize,
    // GDI & icon resources cached by DPI
    icon_big: HICON,
    icon_small: HICON,
    font_search: HFONT,
    font_name: HFONT,
    font_name_bold: HFONT,
    font_sub: HFONT,
    font_mono: HFONT,
    font_small: HFONT,
    edit_brush: isize,
    // Click hit-test rects for top pills, mode toggle, and table headers
    pill_rects: Vec<(RECT, FilterPreset)>,
    mode_btn_rect: RECT,
    col_rects: [(RECT, SortField); 4],
}

impl AppState {
    fn new(hwnd: HWND, index_path: PathBuf) -> Box<Self> {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let theme = detect_theme_with_override();
        let index = FlintIndex::open(&index_path).ok();
        let icon_big = create_flint_icon(32);
        let icon_small = create_flint_icon(16);

        let mut s = Box::new(Self {
            hwnd,
            edit_hwnd: null_mut(),
            orig_edit_proc: 0,
            dpi,
            theme,
            mode: ViewMode::Compact,
            preset: FilterPreset::All,
            sort_by: SortField::Score,
            sort_order: SortOrder::Desc,
            visible: true,
            indexing: false,
            status_notice: None,
            index_path,
            index,
            pending_index: Arc::new(Mutex::new(None)),
            pending_update: Arc::new(Mutex::new(None)),
            pending_usn: Arc::new(Mutex::new(Vec::new())),
            usn_stop: Arc::new(AtomicBool::new(false)),
            available_release: None,
            query: String::new(),
            highlight_terms: Vec::new(),
            hits: Vec::new(),
            stats: SearchStats::default(),
            selected: 0,
            hovered_row: None,
            scroll: 0,
            icon_big,
            icon_small,
            font_search: null_mut(),
            font_name: null_mut(),
            font_name_bold: null_mut(),
            font_sub: null_mut(),
            font_mono: null_mut(),
            font_small: null_mut(),
            edit_brush: 0,
            pill_rects: Vec::new(),
            mode_btn_rect: zero_rect(),
            col_rects: [
                (zero_rect(), SortField::Name),
                (zero_rect(), SortField::Path),
                (zero_rect(), SortField::Size),
                (zero_rect(), SortField::DateModified),
            ],
        });
        s.rebuild_gdi();
        s
    }

    fn rebuild_gdi(&mut self) {
        self.free_gdi();
        self.font_search = make_font("Segoe UI Variable Display", dpi_scale(21, self.dpi), 500);
        self.font_name = make_font("Segoe UI Variable Text", dpi_scale(15, self.dpi), 500);
        self.font_name_bold = make_font("Segoe UI Variable Text", dpi_scale(15, self.dpi), 700);
        self.font_sub = make_font("Cascadia Mono", dpi_scale(12, self.dpi), 400);
        self.font_mono = make_font("Cascadia Mono", dpi_scale(12, self.dpi), 500);
        self.font_small = make_font("Segoe UI Variable Text", dpi_scale(12, self.dpi), 500);
        self.edit_brush = unsafe { CreateSolidBrush(self.theme.surface) } as isize;
    }

    fn free_gdi(&mut self) {
        unsafe {
            for f in [
                self.font_search,
                self.font_name,
                self.font_name_bold,
                self.font_sub,
                self.font_mono,
                self.font_small,
            ] {
                if !f.is_null() {
                    DeleteObject(f);
                }
            }
            if self.edit_brush != 0 {
                DeleteObject(self.edit_brush as _);
                self.edit_brush = 0;
            }
        }
    }

    fn refresh_theme(&mut self) {
        let new_theme = Theme::detect_windows();
        if new_theme.is_dark != self.theme.is_dark {
            self.theme = new_theme;
            apply_windows11_chrome(self.hwnd, self.theme.is_dark);
            self.rebuild_gdi();
            self.invalidate();
        }
    }

    fn run_search(&mut self) {
        self.run_search_inner(true);
    }

    fn run_search_preserve_view(&mut self) {
        self.run_search_inner(false);
    }

    fn run_search_inner(&mut self, reset_view: bool) {
        self.status_notice = None;
        self.highlight_terms = extract_highlight_terms(&self.query);

        let prev_scroll = self.scroll;
        let prev_selected_path = (!reset_view)
            .then(|| self.hits.get(self.selected).map(|h| h.full_path.clone()))
            .flatten();

        let Some(ref idx) = self.index else {
            self.hits.clear();
            return;
        };
        let full_query = format!("{}{}", self.preset.prefix(), self.query.trim());
        let opts = SearchOptions {
            limit: if self.mode == ViewMode::Table {
                500
            } else {
                100
            },
            sort_by: self.sort_by,
            sort_order: self.sort_order,
            force_fuzzy: false,
            auto_fuzzy_fallback: true,
        };
        match idx.search(&full_query, opts) {
            Ok(resp) => {
                self.hits = resp.hits;
                // Populate real file sizes lazily for visible non-dir hits from MFT scans.
                for hit in self.hits.iter_mut().take(48) {
                    if !hit.is_dir
                        && hit.size == 0
                        && let Ok(meta) = std::fs::metadata(&hit.full_path)
                    {
                        hit.size = meta.len();
                    }
                }
                self.stats = resp.stats;
                if reset_view {
                    self.selected = 0;
                    self.hovered_row = None;
                    self.scroll = 0;
                } else {
                    if let Some(prev_path) = prev_selected_path {
                        if let Some(pos) = self.hits.iter().position(|h| h.full_path == prev_path) {
                            self.selected = pos;
                        } else {
                            self.selected = self.selected.min(self.hits.len().saturating_sub(1));
                        }
                    } else {
                        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
                    }
                    let max_scroll = self.hits.len().saturating_sub(self.visible_rows());
                    self.scroll = prev_scroll.min(max_scroll);
                }
            }
            Err(e) => {
                self.hits.clear();
                self.status_notice = Some(e);
            }
        }
        self.invalidate();
    }

    fn start_background_reindex(&mut self) {
        if self.indexing {
            return;
        }
        self.indexing = true;
        self.status_notice = Some("Indexing drives in background...".to_owned());
        self.invalidate();

        let out_path = self.index_path.clone();
        let slot = Arc::clone(&self.pending_index);
        let hwnd_raw = self.hwnd as usize;

        std::thread::spawn(move || {
            let res = build_index_for_targets(&[], &out_path)
                .map(|_| out_path)
                .map_err(|e| e.to_string());
            if let Ok(mut g) = slot.lock() {
                *g = Some(res);
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_INDEX_READY, 0, 0);
            }
        });
    }

    fn start_usn_watcher(&mut self) {
        self.usn_stop.store(true, Ordering::SeqCst);
        let Some(ref idx) = self.index else {
            return;
        };
        let volumes = idx.volumes().to_vec();
        let mut readers = open_usn_readers(&volumes);
        if readers.is_empty() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.usn_stop = Arc::clone(&stop);
        let queue = Arc::clone(&self.pending_usn);
        let hwnd_raw = self.hwnd as usize;

        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1500));
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let mut batch = Vec::new();
                for r in &mut readers {
                    if let Ok(evs) = r.poll_events() {
                        batch.extend(evs);
                    }
                }
                if !batch.is_empty() {
                    if let Ok(mut g) = queue.lock() {
                        g.extend(batch);
                    }
                    unsafe {
                        PostMessageW(hwnd_raw as HWND, WM_USN_DELTA, 0, 0);
                    }
                }
            }
        });
    }

    fn apply_pending_usn_events(&mut self) {
        let events = self
            .pending_usn
            .lock()
            .ok()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        if events.is_empty() {
            return;
        }
        let Some(ref mut idx) = self.index else {
            return;
        };
        let mut touched_view = false;
        let q_lower = fold_unicode_lower(self.query.trim());
        for ev in events {
            let Some(full_path) = ev.full_path else {
                continue;
            };
            if ev.deleted {
                if self
                    .hits
                    .iter()
                    .any(|h| h.full_path.eq_ignore_ascii_case(&full_path))
                {
                    touched_view = true;
                }
                idx.delta.record_delete_path(&full_path);
            } else if ev.created || ev.renamed_new {
                if q_lower.is_empty()
                    || fold_unicode_lower(&ev.name).contains(&q_lower)
                    || fold_unicode_lower(&full_path).contains(&q_lower)
                {
                    touched_view = true;
                }
                let ext_lower = extract_extension(&ev.name, ev.is_dir).unwrap_or_default();
                idx.delta.record_add(DeltaEntry {
                    full_path,
                    name: ev.name,
                    ext_lower,
                    is_dir: ev.is_dir,
                    size: ev.size,
                    mtime_secs: ev.mtime_secs,
                });
            }
        }
        // Preserve scroll position and selection when live USN changes arrive.
        if self.visible && touched_view {
            self.run_search_preserve_view();
        }
    }

    fn finish_background_reindex(&mut self) {
        self.indexing = false;
        let res = self.pending_index.lock().ok().and_then(|mut g| g.take());
        if let Some(res) = res {
            match res {
                Ok(path) => match FlintIndex::open(&path) {
                    Ok(idx) => {
                        self.index = Some(idx);
                        self.start_usn_watcher();
                        self.run_search_preserve_view();
                        self.status_notice = Some("Index updated.".to_owned());
                    }
                    Err(e) => self.status_notice = Some(format!("Open error: {e}")),
                },
                Err(e) => self.status_notice = Some(format!("Index failed: {e}")),
            }
        }
        self.invalidate();
    }

    fn start_update_check(&mut self) {
        self.status_notice = Some("Checking GitHub for updates...".to_owned());
        self.invalidate();

        let slot = Arc::clone(&self.pending_update);
        let hwnd_raw = self.hwnd as usize;
        let repo = resolve_repo(None);

        std::thread::spawn(move || {
            let res = check_for_update(&repo, VERSION).map_err(|e| e.to_string());
            if let Ok(mut g) = slot.lock() {
                *g = Some(UpdateJobResult::Checked(res));
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_UPDATE_READY, 0, 0);
            }
        });
    }

    fn start_update_install(&mut self) {
        let Some(release) = self.available_release.clone() else {
            return;
        };
        self.status_notice = Some(format!("Downloading & verifying {}...", release.tag_name));
        self.invalidate();

        let slot = Arc::clone(&self.pending_update);
        let hwnd_raw = self.hwnd as usize;
        std::thread::spawn(move || {
            let outcome = std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    download_and_install(&release, "flint.exe", &exe, false)
                        .map(|o| {
                            format!(
                                "Updated to v{} (SHA-256 verified). Restart FLINT to apply.",
                                o.version
                            )
                        })
                        .map_err(|e| e.to_string())
                });
            if let Ok(mut g) = slot.lock() {
                *g = Some(UpdateJobResult::Installed(outcome));
            }
            unsafe {
                PostMessageW(hwnd_raw as HWND, WM_UPDATE_READY, 0, 0);
            }
        });
    }

    fn finish_update_job(&mut self) {
        let res = self.pending_update.lock().ok().and_then(|mut g| g.take());
        match res {
            Some(UpdateJobResult::Checked(Ok(UpdateCheck::UpToDate { current, .. }))) => {
                self.status_notice = Some(format!("FLINT v{current} is up to date."));
            }
            Some(UpdateJobResult::Checked(Ok(UpdateCheck::Available { release, .. }))) => {
                self.status_notice = Some(format!(
                    "Update {} available — right-click tray -> Install Update",
                    release.tag_name
                ));
                self.available_release = Some(release);
            }
            Some(UpdateJobResult::Checked(Err(e))) => {
                self.status_notice = Some(format!("Update check: {e}"));
            }
            Some(UpdateJobResult::Installed(Ok(msg))) => {
                self.available_release = None;
                self.status_notice = Some(msg);
            }
            Some(UpdateJobResult::Installed(Err(e))) => {
                self.status_notice = Some(format!("Update failed: {e}"));
            }
            None => {}
        }
        self.invalidate();
    }

    fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            ViewMode::Compact => ViewMode::Table,
            ViewMode::Table => ViewMode::Compact,
        };
        self.resize_for_mode();
        self.run_search();
    }

    fn resize_for_mode(&mut self) {
        let (w, h) = match self.mode {
            ViewMode::Compact => (dpi_scale(760, self.dpi), dpi_scale(480, self.dpi)),
            ViewMode::Table => (dpi_scale(1160, self.dpi), dpi_scale(700, self.dpi)),
        };
        let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = (sw - w) / 2;
        let y = match self.mode {
            ViewMode::Compact => (sh - h) / 3,
            ViewMode::Table => (sh - h) / 2,
        }
        .max(24);
        unsafe {
            SetWindowPos(self.hwnd, null_mut(), x, y, w, h, SWP_NOZORDER);
        }
        self.layout_edit();
        self.invalidate();
    }

    fn layout_edit(&self) {
        if self.edit_hwnd.is_null() {
            return;
        }
        let mut rc = zero_rect();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let pad = dpi_scale(18, self.dpi);
        let top = dpi_scale(14, self.dpi);
        let edit_h = dpi_scale(32, self.dpi);
        let right_reserve = dpi_scale(118, self.dpi);
        let w = (rc.right - pad * 2 - right_reserve).max(120);
        unsafe {
            SetWindowPos(
                self.edit_hwnd,
                null_mut(),
                pad + dpi_scale(12, self.dpi),
                top + dpi_scale(6, self.dpi),
                w,
                edit_h,
                SWP_NOZORDER,
            );
        }
    }

    fn show_and_focus(&mut self) {
        self.visible = true;
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
            SetFocus(self.edit_hwnd);
            SendMessageW(self.edit_hwnd, 0x00B1 /* EM_SETSEL */, 0, -1);
        }
        self.invalidate();
    }

    fn hide_and_trim_ram(&mut self) {
        self.visible = false;
        unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        let _ = trim_working_set();
    }

    fn list_top(&self) -> i32 {
        let base = dpi_scale(96, self.dpi);
        if self.mode == ViewMode::Table {
            base + dpi_scale(28, self.dpi)
        } else {
            base
        }
    }

    fn status_height(&self) -> i32 {
        dpi_scale(30, self.dpi)
    }

    fn row_height(&self) -> i32 {
        match self.mode {
            ViewMode::Compact => dpi_scale(48, self.dpi),
            ViewMode::Table => dpi_scale(28, self.dpi),
        }
    }

    fn visible_rows(&self) -> usize {
        let mut rc = zero_rect();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let avail = (rc.bottom - self.list_top() - self.status_height()).max(0);
        (avail / self.row_height().max(1)) as usize
    }

    fn move_selection(&mut self, delta: isize) {
        if self.hits.is_empty() {
            return;
        }
        let max_idx = self.hits.len() - 1;
        self.selected = (self.selected as isize + delta).clamp(0, max_idx as isize) as usize;
        let vis = self.visible_rows().max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
        self.invalidate();
    }

    fn execute_selected(&mut self, reveal: bool) {
        if let Some(hit) = self.hits.get(self.selected) {
            let path = hit.full_path.clone();
            if reveal {
                reveal_in_explorer(self.hwnd, &path);
            } else {
                open_path(self.hwnd, &path);
            }
            if self.mode == ViewMode::Compact {
                self.hide_and_trim_ram();
            }
        }
    }

    fn copy_selected_path(&mut self) {
        if let Some(hit) = self.hits.get(self.selected)
            && copy_to_clipboard(self.hwnd, &hit.full_path)
        {
            self.status_notice = Some(format!("Copied: {}", hit.name));
            self.invalidate();
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, null(), 0);
        }
    }

    fn paint(&mut self, hdc: HDC) {
        let mut rc = zero_rect();
        unsafe { GetClientRect(self.hwnd, &mut rc) };
        let w = rc.right.max(1);
        let h = rc.bottom.max(1);

        let mem_dc = unsafe { CreateCompatibleDC(hdc) };
        let bmp = unsafe { CreateCompatibleBitmap(hdc, w, h) };
        let old_bmp = unsafe { SelectObject(mem_dc, bmp) };

        let t = self.theme;
        fill_rect_color(mem_dc, rc, t.bg);

        let pad = dpi_scale(16, self.dpi);
        let top = dpi_scale(12, self.dpi);

        // 1. Search bar surface card + crisp border
        let search_box = RECT {
            left: pad,
            top,
            right: w - pad,
            bottom: top + dpi_scale(44, self.dpi),
        };
        draw_rounded_box(
            mem_dc,
            search_box,
            dpi_scale(8, self.dpi),
            t.surface,
            t.border,
        );

        // Mode toggle pill inside right edge of search bar
        let btn_w = dpi_scale(104, self.dpi);
        let btn_rc = RECT {
            left: search_box.right - btn_w - dpi_scale(6, self.dpi),
            top: search_box.top + dpi_scale(7, self.dpi),
            right: search_box.right - dpi_scale(6, self.dpi),
            bottom: search_box.bottom - dpi_scale(7, self.dpi),
        };
        self.mode_btn_rect = btn_rc;
        draw_rounded_box(
            mem_dc,
            btn_rc,
            dpi_scale(6, self.dpi),
            t.surface_hover,
            t.border,
        );
        let btn_label = if self.mode == ViewMode::Compact {
            "Table  Tab"
        } else {
            "Compact Tab"
        };
        draw_text_line(
            mem_dc,
            btn_label,
            btn_rc,
            self.font_small,
            t.text_secondary,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | 1,
        );

        // 2. Filter pills row + right-side shortcut guide
        let pill_y = search_box.bottom + dpi_scale(8, self.dpi);
        let pill_h = dpi_scale(24, self.dpi);
        let mut px = pad;
        self.pill_rects.clear();
        for preset in FilterPreset::ALL {
            let pw = dpi_scale(
                if preset == FilterPreset::Folders {
                    64
                } else {
                    52
                },
                self.dpi,
            );
            let prc = RECT {
                left: px,
                top: pill_y,
                right: px + pw,
                bottom: pill_y + pill_h,
            };
            let active = self.preset == preset;
            draw_rounded_box(
                mem_dc,
                prc,
                dpi_scale(5, self.dpi),
                if active { t.accent_bg } else { t.bg },
                if active { t.accent } else { t.border },
            );
            draw_text_line(
                mem_dc,
                preset.label(),
                prc,
                self.font_small,
                if active { t.accent } else { t.text_secondary },
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | 1,
            );
            self.pill_rects.push((prc, preset));
            px += pw + dpi_scale(6, self.dpi);
        }

        let brand_rc = RECT {
            left: px + dpi_scale(8, self.dpi),
            top: pill_y,
            right: w - pad,
            bottom: pill_y + pill_h,
        };
        draw_text_line(
            mem_dc,
            "Enter Open  ·  Ctrl+Enter Reveal  ·  Ctrl+C Copy",
            brand_rc,
            self.font_small,
            t.text_muted,
            DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        // 3. Optional Table column headers
        let list_top = self.list_top();
        let status_top = h - self.status_height();
        if self.mode == ViewMode::Table {
            let hdr_rc = RECT {
                left: 0,
                top: list_top - dpi_scale(28, self.dpi),
                right: w,
                bottom: list_top,
            };
            fill_rect_color(mem_dc, hdr_rc, t.surface);
            draw_hline(mem_dc, 0, w, hdr_rc.top, t.border);
            draw_hline(mem_dc, 0, w, hdr_rc.bottom - 1, t.border);

            let (c0, c1, c2, c3) = table_column_xs(w, pad, self.dpi);
            let cols = [
                ("Name", c0, c1, SortField::Name),
                ("Path", c1, c2, SortField::Path),
                ("Size", c2, c3, SortField::Size),
                ("Modified", c3, w - pad, SortField::DateModified),
            ];
            for (i, (title, x0, x1, field)) in cols.into_iter().enumerate() {
                let crc = RECT {
                    left: x0,
                    top: hdr_rc.top,
                    right: x1,
                    bottom: hdr_rc.bottom,
                };
                self.col_rects[i] = (crc, field);
                let label = if self.sort_by == field {
                    let arrow = if self.sort_order == SortOrder::Asc {
                        " ▲"
                    } else {
                        " ▼"
                    };
                    format!("{title}{arrow}")
                } else {
                    title.to_owned()
                };
                let align = if field == SortField::Size {
                    DT_RIGHT
                } else {
                    DT_LEFT
                };
                draw_text_line(
                    mem_dc,
                    &label,
                    RECT {
                        left: x0 + dpi_scale(6, self.dpi),
                        right: x1 - dpi_scale(6, self.dpi),
                        ..crc
                    },
                    self.font_small,
                    if self.sort_by == field {
                        t.accent
                    } else {
                        t.text_secondary
                    },
                    DT_SINGLELINE | DT_VCENTER | align | DT_NOPREFIX,
                );
            }
        }

        // 4. Virtualized result rows — strictly bounded so NO row clips into status footer!
        let vis = self.visible_rows();
        if self.index.is_none() {
            let msg = if self.indexing {
                "Building FLINT index for the first time — scanning in parallel..."
            } else {
                "No flint.idx found. Press Ctrl+R to index your drives."
            };
            draw_text_line(
                mem_dc,
                msg,
                RECT {
                    left: pad,
                    top: list_top + dpi_scale(24, self.dpi),
                    right: w - pad,
                    bottom: list_top + dpi_scale(64, self.dpi),
                },
                self.font_name,
                t.text_secondary,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | 1,
            );
        } else if self.hits.is_empty() {
            draw_text_line(
                mem_dc,
                "No matching files.",
                RECT {
                    left: pad,
                    top: list_top + dpi_scale(24, self.dpi),
                    right: w - pad,
                    bottom: list_top + dpi_scale(64, self.dpi),
                },
                self.font_name,
                t.text_muted,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | 1,
            );
        } else {
            let row_h = self.row_height();
            let (c0, c1, c2, c3) = table_column_xs(w, pad, self.dpi);
            let scroll_gutter = dpi_scale(10, self.dpi);

            for i in 0..vis {
                let hit_idx = self.scroll + i;
                let Some(hit) = self.hits.get(hit_idx) else {
                    break;
                };
                let y = list_top + (i as i32) * row_h;
                if y + row_h > status_top {
                    break;
                }
                let row_rc = RECT {
                    left: 0,
                    top: y,
                    right: w - scroll_gutter,
                    bottom: y + row_h,
                };
                let is_sel = hit_idx == self.selected;
                let is_hov = self.hovered_row == Some(hit_idx);
                if is_sel {
                    fill_rect_color(mem_dc, row_rc, t.row_selected);
                    fill_rect_color(
                        mem_dc,
                        RECT {
                            left: 0,
                            top: row_rc.top + 2,
                            right: dpi_scale(3, self.dpi),
                            bottom: row_rc.bottom - 2,
                        },
                        t.accent,
                    );
                } else if is_hov {
                    fill_rect_color(mem_dc, row_rc, t.surface_hover);
                }

                let base_color = if hit.is_dir {
                    t.dir_badge
                } else {
                    t.text_primary
                };

                if self.mode == ViewMode::Compact {
                    let size_w = dpi_scale(96, self.dpi);
                    let badge = if hit.is_dir { "[DIR] " } else { "" };
                    let title = format!("{badge}{}", hit.name);
                    let name_rc = RECT {
                        left: pad + dpi_scale(4, self.dpi),
                        top: y + dpi_scale(4, self.dpi),
                        right: w - pad - size_w - scroll_gutter,
                        bottom: y + dpi_scale(24, self.dpi),
                    };
                    draw_highlighted_name(
                        mem_dc,
                        &title,
                        &self.highlight_terms,
                        name_rc,
                        self.font_name,
                        self.font_name_bold,
                        base_color,
                        t.accent,
                    );

                    let path_rc = RECT {
                        left: pad + dpi_scale(4, self.dpi),
                        top: y + dpi_scale(24, self.dpi),
                        right: w - pad - size_w - scroll_gutter,
                        bottom: y + row_h - dpi_scale(4, self.dpi),
                    };
                    draw_text_line(
                        mem_dc,
                        &hit.parent_path,
                        path_rc,
                        self.font_sub,
                        t.text_muted,
                        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );

                    let size_rc = RECT {
                        left: w - pad - size_w - scroll_gutter,
                        top: y,
                        right: w - pad - scroll_gutter,
                        bottom: y + row_h,
                    };
                    let size_label = if hit.is_dir && hit.size == 0 {
                        "—".to_owned()
                    } else {
                        format_bytes(hit.size)
                    };
                    draw_text_line(
                        mem_dc,
                        &size_label,
                        size_rc,
                        self.font_mono,
                        t.text_secondary,
                        DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX,
                    );
                } else {
                    let badge = if hit.is_dir { "▸ " } else { "  " };
                    let title = format!("{badge}{}", hit.name);
                    draw_highlighted_name(
                        mem_dc,
                        &title,
                        &self.highlight_terms,
                        RECT {
                            left: c0 + dpi_scale(4, self.dpi),
                            top: y,
                            right: c1 - dpi_scale(8, self.dpi),
                            bottom: y + row_h,
                        },
                        self.font_name,
                        self.font_name_bold,
                        base_color,
                        t.accent,
                    );
                    draw_text_line(
                        mem_dc,
                        &hit.parent_path,
                        RECT {
                            left: c1 + dpi_scale(6, self.dpi),
                            top: y,
                            right: c2 - dpi_scale(8, self.dpi),
                            bottom: y + row_h,
                        },
                        self.font_sub,
                        t.text_muted,
                        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                    let size_label = if hit.is_dir && hit.size == 0 {
                        "—".to_owned()
                    } else {
                        format_bytes(hit.size)
                    };
                    draw_text_line(
                        mem_dc,
                        &size_label,
                        RECT {
                            left: c2 + dpi_scale(4, self.dpi),
                            top: y,
                            right: c3 - dpi_scale(6, self.dpi),
                            bottom: y + row_h,
                        },
                        self.font_mono,
                        t.text_secondary,
                        DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX,
                    );
                    draw_text_line(
                        mem_dc,
                        &format_local_date(hit.mtime_secs),
                        RECT {
                            left: c3 + dpi_scale(6, self.dpi),
                            top: y,
                            right: w - pad - scroll_gutter,
                            bottom: y + row_h,
                        },
                        self.font_mono,
                        t.text_muted,
                        DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX,
                    );
                }
            }

            // Crisp 4px Windows 11 scrollbar thumb when list overflows
            if self.hits.len() > vis && vis > 0 {
                let track_h = (status_top - list_top - dpi_scale(8, self.dpi)).max(24);
                let thumb_h = ((track_h as f64) * (vis as f64 / self.hits.len() as f64))
                    .clamp(dpi_scale(24, self.dpi) as f64, track_h as f64)
                    as i32;
                let max_scroll = (self.hits.len() - vis).max(1);
                let ratio = self.scroll as f64 / max_scroll as f64;
                let thumb_y =
                    list_top + dpi_scale(4, self.dpi) + ((track_h - thumb_h) as f64 * ratio) as i32;
                let thumb_rc = RECT {
                    left: w - dpi_scale(7, self.dpi),
                    top: thumb_y,
                    right: w - dpi_scale(3, self.dpi),
                    bottom: thumb_y + thumb_h,
                };
                draw_rounded_box(
                    mem_dc,
                    thumb_rc,
                    dpi_scale(4, self.dpi),
                    t.scroll_thumb,
                    t.scroll_thumb,
                );
            }
        }

        // 5. Crisp telemetry status footer (real numbers, never faked)
        let status_rc = RECT {
            left: 0,
            top: status_top,
            right: w,
            bottom: h,
        };
        fill_rect_color(mem_dc, status_rc, t.status_bg);
        draw_hline(mem_dc, 0, w, status_top, t.border);

        let mem = current_process_memory();
        let priv_mb = mem.private_bytes as f64 / (1024.0 * 1024.0);
        let left_status = if let Some(ref note) = self.status_notice {
            note.clone()
        } else if let Some(ref idx) = self.index {
            let fuzzy_tag = if self.stats.used_fuzzy_fallback {
                " · fuzzy"
            } else {
                ""
            };
            format!(
                "{} / {} items  ·  {:.2} ms{fuzzy_tag}",
                format_count(self.stats.total_matches),
                format_count(idx.entry_count()),
                self.stats.elapsed_us as f64 / 1000.0
            )
        } else {
            "No index loaded".to_owned()
        };
        draw_text_line(
            mem_dc,
            &left_status,
            RECT {
                left: pad,
                top: status_top,
                right: w / 2 + dpi_scale(100, self.dpi),
                bottom: h,
            },
            self.font_mono,
            t.text_secondary,
            DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        let right_status = if self.mode == ViewMode::Compact {
            format!("v{VERSION}  ·  RAM {priv_mb:.1} MB  ·  Alt+Space")
        } else {
            format!("v{VERSION}  ·  RAM {priv_mb:.1} MB  ·  Ctrl+R Reindex  ·  Alt+Space")
        };
        draw_text_line(
            mem_dc,
            &right_status,
            RECT {
                left: w / 2 - dpi_scale(20, self.dpi),
                top: status_top,
                right: w - pad,
                bottom: h,
            },
            self.font_mono,
            t.text_muted,
            DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        unsafe {
            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(bmp);
            DeleteDC(mem_dc);
        }
    }
}

fn extract_highlight_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|t| !t.starts_with('!') && *t != "|" && !t.contains(':'))
        .map(|t| fold_unicode_lower(t.trim_matches('"').trim_start_matches('~')))
        .filter(|t| !t.is_empty())
        .collect()
}

/// Renders a filename with matched query terms highlighted in Flint Ember (`accent_color`).
#[allow(clippy::too_many_arguments)]
fn draw_highlighted_name(
    hdc: HDC,
    text: &str,
    terms: &[String],
    rc: RECT,
    font_regular: HFONT,
    font_bold: HFONT,
    base_color: u32,
    accent_color: u32,
) {
    if terms.is_empty() {
        draw_text_line(
            hdc,
            text,
            rc,
            font_regular,
            base_color,
            DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        return;
    }

    // Build byte-level highlight mask using folded lowercase text (fallback safely for non-ASCII).
    let chars: Vec<char> = text.chars().collect();
    let mut hi = vec![false; chars.len()];
    let folded_chars: Vec<char> = chars
        .iter()
        .map(|&c| {
            if c == '\u{0130}' {
                'i'
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        })
        .collect();
    let folded: String = folded_chars.iter().collect();

    for term in terms {
        let term_chars: Vec<char> = term.chars().collect();
        if term_chars.is_empty() || term_chars.len() > folded_chars.len() {
            continue;
        }
        // First try contiguous substring highlight
        let mut matched_sub = false;
        let mut start = 0usize;
        while start + term_chars.len() <= folded_chars.len() {
            if folded_chars[start..start + term_chars.len()] == term_chars[..] {
                for slot in &mut hi[start..start + term_chars.len()] {
                    *slot = true;
                }
                matched_sub = true;
                start += term_chars.len();
            } else {
                start += 1;
            }
        }
        // If no contiguous match (fuzzy), highlight subsequence chars in order!
        if !matched_sub {
            let mut ti = 0usize;
            for (ci, &ch) in folded_chars.iter().enumerate() {
                if ti < term_chars.len() && ch == term_chars[ti] {
                    hi[ci] = true;
                    ti += 1;
                }
            }
        }
    }
    let _ = folded;

    // Draw contiguous runs of (highlighted vs normal) left-to-right within `rc`.
    let mut x = rc.left;
    let mut idx = 0usize;
    while idx < chars.len() && x < rc.right {
        let is_hi = hi[idx];
        let start = idx;
        while idx < chars.len() && hi[idx] == is_hi {
            idx += 1;
        }
        let seg: String = chars[start..idx].iter().collect();
        let wide = wide_null(&seg);
        let font = if is_hi { font_bold } else { font_regular };
        let color = if is_hi { accent_color } else { base_color };

        let mut seg_rc = RECT {
            left: x,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        };
        unsafe {
            let old = SelectObject(hdc, font);
            SetBkMode(hdc, TRANSPARENT as i32);
            SetTextColor(hdc, color);
            DrawTextW(
                hdc,
                wide.as_ptr(),
                (wide.len() - 1) as i32,
                &mut seg_rc,
                DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            let mut sz = SIZE { cx: 0, cy: 0 };
            GetTextExtentPoint32W(hdc, wide.as_ptr(), (wide.len() - 1) as i32, &mut sz);
            SelectObject(hdc, old);
            x += sz.cx;
        }
    }
}

fn table_column_xs(w: i32, pad: i32, dpi: u32) -> (i32, i32, i32, i32) {
    let date_w = dpi_scale(148, dpi);
    let size_w = dpi_scale(96, dpi);
    let c3 = (w - pad - date_w - dpi_scale(10, dpi)).max(pad + 200);
    let c2 = (c3 - size_w).max(pad + 150);
    let usable = (c2 - pad).max(100);
    let c0 = pad;
    let c1 = pad + (usable * 36) / 100;
    (c0, c1, c2, c3)
}

fn detect_theme_with_override() -> Theme {
    if let Some(pos) = std::env::args().position(|a| a == "--theme")
        && let Some(mode) = std::env::args().nth(pos + 1)
    {
        if mode.eq_ignore_ascii_case("light") {
            return Theme::light();
        }
        if mode.eq_ignore_ascii_case("dark") {
            return Theme::dark();
        }
    }
    Theme::detect_windows()
}

fn default_index_path() -> PathBuf {
    if let Some(pos) = std::env::args().position(|a| a == "--index")
        && let Some(p) = std::env::args().nth(pos + 1)
    {
        return PathBuf::from(p);
    }
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    base.join("Flint").join("flint.idx")
}

fn main() {
    cleanup_old_binary();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let hinst = unsafe { GetModuleHandleW(null()) };
    let class_name = wide_null("FlintMainWindow");
    let wc = WNDCLASSW {
        style: 0x0008, // CS_DBLCLKS
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: null_mut(),
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe { RegisterClassW(&wc) };

    let title = wide_null("FLINT");
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            760,
            480,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    let mut state = AppState::new(hwnd, default_index_path());
    apply_windows11_chrome(hwnd, state.theme.is_dark);

    // Apply procedural FLINT Ember icons to titlebar + taskbar
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_BIG as WPARAM,
            state.icon_big as LPARAM,
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            state.icon_small as LPARAM,
        );
    }

    let edit_class = wide_null("EDIT");
    let edit_hwnd = unsafe {
        CreateWindowExW(
            0,
            edit_class.as_ptr(),
            null(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            24,
            18,
            600,
            32,
            hwnd,
            EDIT_ID as HMENU,
            hinst,
            null(),
        )
    };
    state.edit_hwnd = edit_hwnd;
    let cue = wide_null("Search files...  (ext:rs  size:>10mb  dm:today  !node_modules  ~fuzzy)");
    unsafe {
        SendMessageW(edit_hwnd, WM_SETFONT, state.font_search as WPARAM, 1);
        SendMessageW(edit_hwnd, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
        state.orig_edit_proc = SetWindowLongPtrW(
            edit_hwnd,
            GWLP_WNDPROC,
            edit_subclass_proc as *const () as isize,
        );
    }

    let tray_icon = state.icon_small;
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = RegisterHotKey(
            hwnd,
            HOTKEY_ID,
            MOD_ALT | MOD_NOREPEAT,
            0x20, /* VK_SPACE */
        );
        add_tray_icon(hwnd, WM_TRAY, tray_icon);
    }

    unsafe {
        let st = &mut *state_ptr;
        if std::env::args().any(|a| a == "--table") {
            st.mode = ViewMode::Table;
        }
        if let Some(pos) = std::env::args().position(|a| a == "--query")
            && let Some(q) = std::env::args().nth(pos + 1)
        {
            st.query = q.clone();
            let q_w = wide_null(&q);
            SetWindowTextW(st.edit_hwnd, q_w.as_ptr());
        }
        st.resize_for_mode();
        if st.index.is_some() {
            st.start_usn_watcher();
            st.run_search();
        } else {
            st.start_background_reindex();
        }
        st.show_and_focus();
    }

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    unsafe {
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };

    if msg == WM_KEYDOWN {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0 };
        match wparam as u16 {
            VK_DOWN => {
                st.move_selection(1);
                return 0;
            }
            VK_UP => {
                st.move_selection(-1);
                return 0;
            }
            VK_NEXT => {
                let page = st.visible_rows().max(1) as isize;
                st.move_selection(page);
                return 0;
            }
            VK_PRIOR => {
                let page = st.visible_rows().max(1) as isize;
                st.move_selection(-page);
                return 0;
            }
            VK_RETURN => {
                st.execute_selected(ctrl);
                return 0;
            }
            VK_TAB | VK_F11 => {
                st.toggle_mode();
                return 0;
            }
            VK_ESCAPE => {
                if !st.query.is_empty() {
                    st.query.clear();
                    let empty = wide_null("");
                    unsafe { SetWindowTextW(st.edit_hwnd, empty.as_ptr()) };
                    st.run_search();
                } else {
                    st.hide_and_trim_ram();
                }
                return 0;
            }
            b if ctrl && b == b'R' as u16 => {
                st.start_background_reindex();
                return 0;
            }
            b if ctrl && b == b'C' as u16 => {
                let mut s_start: u32 = 0;
                let mut s_end: u32 = 0;
                unsafe {
                    SendMessageW(
                        hwnd,
                        0x00B0, // EM_GETSEL
                        (&mut s_start as *mut u32) as WPARAM,
                        (&mut s_end as *mut u32) as LPARAM,
                    );
                }
                if s_start == s_end {
                    st.copy_selected_path();
                    return 0;
                }
            }
            _ => {}
        }
    }

    let orig: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
        unsafe { std::mem::transmute(st.orig_edit_proc) };
    unsafe { orig(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };

    match msg {
        WM_CREATE => 0,
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            st.layout_edit();
            st.invalidate();
            0
        }
        WM_SETTINGCHANGE => {
            st.refresh_theme();
            0
        }
        WM_DPICHANGED => {
            st.dpi = (wparam & 0xFFFF) as u32;
            st.rebuild_gdi();
            unsafe {
                SendMessageW(st.edit_hwnd, WM_SETFONT, st.font_search as WPARAM, 1);
            }
            st.layout_edit();
            st.invalidate();
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            unsafe {
                SetTextColor(hdc, st.theme.text_primary);
                SetBkColor(hdc, st.theme.surface);
            }
            st.edit_brush
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == EDIT_ID && code == EN_CHANGE {
                let new_q = read_edit_text(st.edit_hwnd);
                if new_q != st.query {
                    st.query = new_q;
                    st.run_search();
                }
                return 0;
            }
            match id {
                MENU_OPEN => st.show_and_focus(),
                MENU_TOGGLE_MODE => {
                    st.show_and_focus();
                    st.toggle_mode();
                }
                MENU_REINDEX => {
                    st.show_and_focus();
                    st.start_background_reindex();
                }
                MENU_CHECK_UPDATE => {
                    st.show_and_focus();
                    st.start_update_check();
                }
                MENU_INSTALL_UPDATE => {
                    st.show_and_focus();
                    st.start_update_install();
                }
                CTX_OPEN => st.execute_selected(false),
                CTX_REVEAL => st.execute_selected(true),
                CTX_COPY_PATH => st.copy_selected_path(),
                CTX_COPY_NAME => {
                    if let Some(hit) = st.hits.get(st.selected)
                        && copy_to_clipboard(hwnd, &hit.name)
                    {
                        st.status_notice = Some(format!("Copied name: {}", hit.name));
                        st.invalidate();
                    }
                }
                CTX_COPY_PARENT => {
                    if let Some(hit) = st.hits.get(st.selected)
                        && copy_to_clipboard(hwnd, &hit.parent_path)
                    {
                        st.status_notice = Some("Copied parent folder path.".to_owned());
                        st.invalidate();
                    }
                }
                MENU_EXIT => unsafe {
                    DestroyWindow(hwnd);
                },
                _ => {}
            }
            0
        }
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID {
                if st.visible {
                    st.hide_and_trim_ram();
                } else {
                    st.show_and_focus();
                }
            }
            0
        }
        WM_TRAY => {
            let ev = (lparam & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                if st.visible {
                    st.hide_and_trim_ram();
                } else {
                    st.show_and_focus();
                }
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(
                    hwnd,
                    st.available_release.as_ref().map(|r| r.tag_name.as_str()),
                );
            }
            0
        }
        WM_INDEX_READY => {
            st.finish_background_reindex();
            0
        }
        WM_UPDATE_READY => {
            st.finish_update_job();
            0
        }
        WM_USN_DELTA => {
            st.apply_pending_usn_events();
            0
        }
        WM_RBUTTONUP => {
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let list_top = st.list_top();
            if y >= list_top {
                let row = ((y - list_top) / st.row_height().max(1)) as usize;
                let idx = st.scroll + row;
                if idx < st.hits.len() {
                    st.selected = idx;
                    st.invalidate();
                    show_row_context_menu(hwnd);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let list_top = st.list_top();
            let mut rc = zero_rect();
            unsafe { GetClientRect(hwnd, &mut rc) };
            let status_top = rc.bottom - st.status_height();
            let new_hov = if y >= list_top && y < status_top {
                let row = ((y - list_top) / st.row_height().max(1)) as usize;
                let idx = st.scroll + row;
                (idx < st.hits.len()).then_some(idx)
            } else {
                None
            };
            if new_hov != st.hovered_row {
                st.hovered_row = new_hov;
                st.invalidate();
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as i16) as i32;
            let step = if delta > 0 { -3 } else { 3 };
            let max_scroll = st.hits.len().saturating_sub(st.visible_rows());
            st.scroll = (st.scroll as isize + step).clamp(0, max_scroll as isize) as usize;
            st.invalidate();
            0
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;

            if pt_in_rect(x, y, st.mode_btn_rect) {
                st.toggle_mode();
                return 0;
            }
            for &(prc, preset) in &st.pill_rects {
                if pt_in_rect(x, y, prc) {
                    st.preset = preset;
                    st.run_search();
                    return 0;
                }
            }
            if st.mode == ViewMode::Table {
                for &(crc, field) in &st.col_rects {
                    if pt_in_rect(x, y, crc) {
                        if st.sort_by == field {
                            st.sort_order = match st.sort_order {
                                SortOrder::Asc => SortOrder::Desc,
                                SortOrder::Desc => SortOrder::Asc,
                            };
                        } else {
                            st.sort_by = field;
                            st.sort_order = match field {
                                SortField::Size | SortField::DateModified => SortOrder::Desc,
                                _ => SortOrder::Asc,
                            };
                        }
                        st.run_search();
                        return 0;
                    }
                }
            }

            let list_top = st.list_top();
            if y >= list_top {
                let row = ((y - list_top) / st.row_height().max(1)) as usize;
                let idx = st.scroll + row;
                if idx < st.hits.len() {
                    st.selected = idx;
                    st.invalidate();
                }
            }
            unsafe { SetFocus(st.edit_hwnd) };
            0
        }
        WM_LBUTTONDBLCLK => {
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if y >= st.list_top() {
                st.execute_selected(false);
            }
            0
        }
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            st.paint(hdc);
            unsafe { EndPaint(hwnd, &ps) };
            0
        }
        WM_CLOSE => {
            st.hide_and_trim_ram();
            0
        }
        WM_DESTROY => {
            st.usn_stop.store(true, Ordering::SeqCst);
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
                remove_tray_icon(hwnd);
                if !st.icon_big.is_null() {
                    DestroyIcon(st.icon_big);
                }
                if !st.icon_small.is_null() {
                    DestroyIcon(st.icon_small);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            st.free_gdi();
            unsafe { drop(Box::from_raw(ptr)) };
            unsafe { PostQuitMessage(0) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_row_context_menu(hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let s_open = wide_null("Open\tEnter");
        let s_rev = wide_null("Reveal in Explorer\tCtrl+Enter");
        let s_cp = wide_null("Copy Full Path\tCtrl+C");
        let s_cn = wide_null("Copy Filename");
        let s_cd = wide_null("Copy Parent Folder");
        AppendMenuW(menu, MF_STRING, CTX_OPEN, s_open.as_ptr());
        AppendMenuW(menu, MF_STRING, CTX_REVEAL, s_rev.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, CTX_COPY_PATH, s_cp.as_ptr());
        AppendMenuW(menu, MF_STRING, CTX_COPY_NAME, s_cn.as_ptr());
        AppendMenuW(menu, MF_STRING, CTX_COPY_PARENT, s_cd.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(menu, TPM_LEFTALIGN, pt.x, pt.y, 0, hwnd, null());
        DestroyMenu(menu);
    }
}

fn show_tray_menu(hwnd: HWND, pending_tag: Option<&str>) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let s_open = wide_null("Open FLINT (Alt+Space)");
        let s_mode = wide_null("Switch Compact / Table View");
        let s_re = wide_null("Re-index Drives");
        let s_upd = wide_null("Check for Updates (GitHub)");
        let s_exit = wide_null("Exit FLINT");
        AppendMenuW(menu, MF_STRING, MENU_OPEN, s_open.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_TOGGLE_MODE, s_mode.as_ptr());
        AppendMenuW(menu, MF_STRING, MENU_REINDEX, s_re.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        if let Some(tag) = pending_tag {
            let s_inst = wide_null(&format!("Install Update {tag}"));
            AppendMenuW(menu, MF_STRING, MENU_INSTALL_UPDATE, s_inst.as_ptr());
        } else {
            AppendMenuW(menu, MF_STRING, MENU_CHECK_UPDATE, s_upd.as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, s_exit.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
    }
}

fn read_edit_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn make_font(face: &str, height: i32, weight: i32) -> HFONT {
    let face_w = wide_null(face);
    unsafe {
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            face_w.as_ptr(),
        )
    }
}

fn fill_rect_color(hdc: HDC, rc: RECT, color: u32) {
    unsafe {
        let br = CreateSolidBrush(color);
        FillRect(hdc, &rc, br);
        DeleteObject(br);
    }
}

fn draw_rounded_box(hdc: HDC, rc: RECT, radius: i32, fill: u32, border: u32) {
    unsafe {
        let br = CreateSolidBrush(fill);
        let pen = CreatePen(PS_SOLID, 1, border);
        let old_br = SelectObject(hdc, br);
        let old_pen = SelectObject(hdc, pen);
        if radius > 0 {
            RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius);
        } else {
            Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);
        }
        SelectObject(hdc, old_br);
        SelectObject(hdc, old_pen);
        DeleteObject(br);
        DeleteObject(pen);
    }
}

fn draw_hline(hdc: HDC, x0: i32, x1: i32, y: i32, color: u32) {
    unsafe {
        let pen = CreatePen(PS_SOLID, 1, color);
        let old = SelectObject(hdc, pen);
        MoveToEx(hdc, x0, y, null_mut());
        LineTo(hdc, x1, y);
        SelectObject(hdc, old);
        DeleteObject(pen);
    }
}

fn draw_text_line(hdc: HDC, text: &str, mut rc: RECT, font: HFONT, color: u32, flags: u32) {
    let wide = wide_null(text);
    unsafe {
        let old = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, color);
        DrawTextW(hdc, wide.as_ptr(), (wide.len() - 1) as i32, &mut rc, flags);
        SelectObject(hdc, old);
    }
}

#[inline]
const fn pt_in_rect(x: i32, y: i32, rc: RECT) -> bool {
    x >= rc.left && x <= rc.right && y >= rc.top && y <= rc.bottom
}

#[inline]
const fn zero_rect() -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_terms_skip_modifiers_and_negations() {
        let t = extract_highlight_terms("ext:rs !node_modules \"Cargo.toml\" ~flint | main");
        assert_eq!(t, vec!["cargo.toml", "flint", "main"]);
    }
}
