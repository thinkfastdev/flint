//! FLINT — Native 64-bit Windows 11 file search UI.
//! Direct2D / DirectWrite + Windows 11 Mica backdrop + real shell icons + preview pane
//! + interactive scrollbar + resizable columns + multi-select + bookmarks + settings.

#![windows_subsystem = "windows"]

mod actions;
mod config;
mod icons;
mod preview;
mod theme;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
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
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_CAP_STYLE_ROUND, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_HIT_TEST_METRICS, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, HBRUSH, HDC, HFONT,
    InvalidateRect, PAINTSTRUCT, SetBkColor, SetTextColor,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MOD_NOREPEAT, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus,
    UnregisterHotKey, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_F2, VK_F11, VK_NEXT, VK_PRIOR,
    VK_RETURN, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, EN_CHANGE, ES_AUTOHSCROLL, GWLP_USERDATA,
    GWLP_WNDPROC, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, HICON, HMENU, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_SIZEWE, LoadCursorW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, TranslateMessage,
    WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT, WM_SETICON,
    WM_SETTINGCHANGE, WM_SIZE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};
use windows::core::{Interface, PCWSTR, w};

use actions::{
    add_tray_icon, apply_windows11_mica, copy_to_clipboard, create_flint_icon,
    delete_to_recycle_bin, open_in_terminal, open_path, pick_export_path, remove_tray_icon,
    reveal_in_explorer, wide_null,
};
use config::{AppConfig, HotkeyPreset, ThemePref};
use icons::IconCache;
use preview::{PreviewContent, load_preview};
use theme::{Theme, format_bytes, format_count, format_local_date};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const WM_TRAY: u32 = WM_APP + 1;
const WM_INDEX_READY: u32 = WM_APP + 2;
const WM_UPDATE_READY: u32 = WM_APP + 3;
const WM_USN_DELTA: u32 = WM_APP + 4;
const HOTKEY_ID: i32 = 0xF117;
const EDIT_ID: usize = 1001;
const RENAME_EDIT_ID: usize = 1002;
const EM_SETCUEBANNER: u32 = 0x1501;

// Tray menu IDs
const MENU_OPEN: usize = 2001;
const MENU_TOGGLE_MODE: usize = 2002;
const MENU_REINDEX: usize = 2003;
const MENU_CHECK_UPDATE: usize = 2004;
const MENU_INSTALL_UPDATE: usize = 2005;
const MENU_EXIT: usize = 2006;

// Row context menu IDs
const CTX_OPEN: usize = 3001;
const CTX_REVEAL: usize = 3002;
const CTX_TERMINAL: usize = 3003;
const CTX_RENAME: usize = 3004;
const CTX_DELETE: usize = 3005;
const CTX_COPY_PATH: usize = 3006;
const CTX_COPY_NAME: usize = 3007;
const CTX_COPY_PARENT: usize = 3008;
const CTX_EXPORT: usize = 3009;

// Settings menu IDs
const SET_THEME_SYS: usize = 4001;
const SET_THEME_DARK: usize = 4002;
const SET_THEME_LIGHT: usize = 4003;
const SET_HK_BASE: usize = 4010; // ..4013
const SET_REINDEX: usize = 4020;
const SET_EXPORT: usize = 4021;
const SET_SVC_TOGGLE: usize = 4022;
const SET_CHECK_UPDATE: usize = 4023;
const SET_INSTALL_UPDATE: usize = 4024;
const SET_ABOUT: usize = 4025;

// Bookmarks / recent dropdown IDs
const BM_TOGGLE_CURRENT: usize = 5001;
const BM_ITEM_BASE: usize = 5100;
const REC_ITEM_BASE: usize = 5200;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderBtn {
    Clear,
    Bookmark,
    Preview,
    Mode,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
enum DragState {
    None,
    Scrollbar { grab_offset_y: f32 },
    ColResize { split_index: usize }, // 0 = Name|Path, 1 = Path|Size
}

enum UpdateJobResult {
    Checked(Result<UpdateCheck, String>),
    Installed(Result<String, String>),
}

struct AppState {
    hwnd: HWND,
    edit_hwnd: HWND,
    orig_edit_proc: isize,
    rename_hwnd: Option<HWND>,
    orig_rename_proc: isize,
    rename_target_idx: Option<usize>,
    dpi: u32,
    cfg: AppConfig,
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
    anchor: usize,
    multi_sel: BTreeSet<usize>,
    hovered_row: Option<usize>,
    hovered_btn: Option<HeaderBtn>,
    hover_scroll_thumb: bool,
    scroll: usize,
    drag: DragState,

    // Cached preview of the currently selected row
    preview_path: String,
    preview_content: PreviewContent,

    // Direct2D / DirectWrite / GDI resources
    d2d_factory: ID2D1Factory,
    dw_factory: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    stroke_round: Option<ID2D1StrokeStyle>,
    fmt_name: IDWriteTextFormat,
    fmt_sub: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_right: IDWriteTextFormat,
    fmt_mono: IDWriteTextFormat,
    fmt_mono_right: IDWriteTextFormat,
    fmt_code: IDWriteTextFormat,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    icon_big: HICON,
    icon_small: HICON,
    icons: IconCache,

    // Computed layout hit-test rects (DIPs)
    btn_rects: Vec<(D2D_RECT_F, HeaderBtn)>,
    tab_rects: Vec<(D2D_RECT_F, FilterPreset)>,
    col_rects: [(D2D_RECT_F, SortField); 4],
    col_splits: [f32; 2], // x positions of Name|Path and Path|Size dividers
    scroll_track_rect: D2D_RECT_F,
    scroll_thumb_rect: D2D_RECT_F,
}

impl AppState {
    fn new(hwnd: HWND, index_path: PathBuf) -> Option<Box<Self>> {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let mut cfg = AppConfig::load();
        if let Some(pos) = std::env::args().position(|a| a == "--theme")
            && let Some(m) = std::env::args().nth(pos + 1)
        {
            cfg.theme = ThemePref::parse(&m);
        }
        if std::env::args().any(|a| a == "--table") {
            cfg.start_in_table = true;
        }
        if std::env::args().any(|a| a == "--preview") {
            cfg.show_preview = true;
        }
        let theme = Theme::resolve(cfg.theme);
        let index = FlintIndex::open(&index_path).ok();

        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let dw_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;

        let stroke_props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            ..Default::default()
        };
        let stroke_round = unsafe { d2d_factory.CreateStrokeStyle(&stroke_props, None) }.ok();

        let fmt_name = make_text_format(
            &dw_factory,
            "Segoe UI Variable Text",
            13.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        )?;
        let fmt_sub = make_text_format(
            &dw_factory,
            "Segoe UI Variable Text",
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        )?;
        let fmt_small = make_text_format(
            &dw_factory,
            "Segoe UI Variable Text",
            12.0,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        )?;
        let fmt_small_right = make_text_format(
            &dw_factory,
            "Segoe UI Variable Text",
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            true,
        )?;
        let fmt_mono = make_text_format(
            &dw_factory,
            "Cascadia Mono",
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            true,
        )?;
        let fmt_mono_right = make_text_format(
            &dw_factory,
            "Cascadia Mono",
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            true,
        )?;
        let fmt_code = make_text_format(
            &dw_factory,
            "Cascadia Mono",
            11.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            false,
        )?;

        let mode = if cfg.start_in_table {
            ViewMode::Table
        } else {
            ViewMode::Compact
        };

        let mut s = Box::new(Self {
            hwnd,
            edit_hwnd: HWND::default(),
            orig_edit_proc: 0,
            rename_hwnd: None,
            orig_rename_proc: 0,
            rename_target_idx: None,
            dpi,
            cfg,
            theme,
            mode,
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
            anchor: 0,
            multi_sel: BTreeSet::new(),
            hovered_row: None,
            hovered_btn: None,
            hover_scroll_thumb: false,
            scroll: 0,
            drag: DragState::None,
            preview_path: String::new(),
            preview_content: PreviewContent::Empty,
            d2d_factory,
            dw_factory,
            rt: None,
            stroke_round,
            fmt_name,
            fmt_sub,
            fmt_small,
            fmt_small_right,
            fmt_mono,
            fmt_mono_right,
            fmt_code,
            edit_font: HFONT::default(),
            edit_brush: HBRUSH::default(),
            icon_big: create_flint_icon(32),
            icon_small: create_flint_icon(16),
            icons: IconCache::new(),
            btn_rects: Vec::new(),
            tab_rects: Vec::new(),
            col_rects: [
                (zero_d2d_rect(), SortField::Name),
                (zero_d2d_rect(), SortField::Path),
                (zero_d2d_rect(), SortField::Size),
                (zero_d2d_rect(), SortField::DateModified),
            ],
            col_splits: [0.0, 0.0],
            scroll_track_rect: zero_d2d_rect(),
            scroll_thumb_rect: zero_d2d_rect(),
        });
        s.rebuild_edit_gdi();
        Some(s)
    }

    #[inline]
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    #[inline]
    fn px(&self, dip: f32) -> i32 {
        (dip * self.scale()).round() as i32
    }

    fn client_dip(&self) -> (f32, f32) {
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        let s = self.scale();
        ((rc.right.max(1) as f32) / s, (rc.bottom.max(1) as f32) / s)
    }

    fn ensure_render_target(&mut self) -> Option<ID2D1HwndRenderTarget> {
        if let Some(ref rt) = self.rt {
            return Some(rt.clone());
        }
        let mut rc = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut rc) };
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: self.dpi as f32,
            dpiY: self.dpi as f32,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: D2D_SIZE_U {
                width: rc.right.max(1) as u32,
                height: rc.bottom.max(1) as u32,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = unsafe {
            self.d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
        }
        .ok()?;
        self.rt = Some(rt.clone());
        Some(rt)
    }

    fn discard_render_target(&mut self) {
        self.icons.clear();
        self.preview_path.clear();
        self.preview_content = PreviewContent::Empty;
        self.rt = None;
    }

    fn rebuild_edit_gdi(&mut self) {
        unsafe {
            if !self.edit_font.is_invalid() {
                let _ = DeleteObject(self.edit_font);
            }
            if !self.edit_brush.is_invalid() {
                let _ = DeleteObject(self.edit_brush);
            }
            self.edit_font = CreateFontW(
                -self.px(18.0),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5, // CLEARTYPE_QUALITY
                0,
                w!("Segoe UI Variable Display"),
            );
            self.edit_brush = CreateSolidBrush(COLORREF(self.theme.edit_bg_colorref));
            if !self.edit_hwnd.is_invalid() {
                SendMessageW(
                    self.edit_hwnd,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
            }
        }
    }

    fn apply_theme_pref(&mut self, pref: ThemePref) {
        self.cfg.theme = pref;
        self.cfg.save();
        self.theme = Theme::resolve(pref);
        apply_windows11_mica(self.hwnd, self.theme.is_dark);
        self.rebuild_edit_gdi();
        self.invalidate();
    }

    fn apply_hotkey(&mut self, preset: HotkeyPreset) {
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, HOTKEY_ID);
            let (mods, vk) = preset.to_win32();
            if RegisterHotKey(
                self.hwnd,
                HOTKEY_ID,
                windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT,
                vk,
            )
            .is_ok()
            {
                self.cfg.hotkey = preset;
                self.cfg.save();
                self.status_notice = Some(format!("Shortcut set to {}", preset.label()));
            } else {
                // Re-register previous hotkey if chosen one is taken by another app
                let (om, ovk) = self.cfg.hotkey.to_win32();
                let _ = RegisterHotKey(
                    self.hwnd,
                    HOTKEY_ID,
                    windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(om)
                        | MOD_NOREPEAT,
                    ovk,
                );
                self.status_notice = Some(format!("{} is in use by another app", preset.label()));
            }
        }
        self.invalidate();
    }

    fn header_height(&self) -> f32 {
        if self.mode == ViewMode::Table {
            86.0 // 52px search bar + 34px quiet filter tabs
        } else {
            52.0
        }
    }

    fn col_header_height(&self) -> f32 {
        if self.mode == ViewMode::Table {
            28.0
        } else {
            0.0
        }
    }

    fn status_height(&self) -> f32 {
        26.0
    }

    fn row_height(&self) -> f32 {
        if self.mode == ViewMode::Table {
            28.0
        } else {
            44.0
        }
    }

    fn list_top(&self) -> f32 {
        self.header_height() + self.col_header_height()
    }

    fn preview_width(&self, client_w: f32) -> f32 {
        if self.cfg.show_preview && client_w >= 620.0 {
            (client_w * 0.34).clamp(240.0, 420.0)
        } else {
            0.0
        }
    }

    fn visible_rows(&self) -> usize {
        let (_, h) = self.client_dip();
        let avail = (h - self.list_top() - self.status_height()).max(0.0);
        (avail / self.row_height().max(1.0)).floor() as usize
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
        let prev_path = (!reset_view)
            .then(|| self.hits.get(self.selected).map(|h| h.full_path.clone()))
            .flatten();

        let Some(ref idx) = self.index else {
            self.hits.clear();
            return;
        };
        let full_query = format!("{}{}", self.preset.prefix(), self.query.trim());
        let opts = SearchOptions {
            limit: if self.mode == ViewMode::Table {
                300
            } else {
                120
            },
            sort_by: self.sort_by,
            sort_order: self.sort_order,
            force_fuzzy: false,
            auto_fuzzy_fallback: true,
        };
        match idx.search(&full_query, opts) {
            Ok(resp) => {
                let mut hits = resp.hits;
                // Apply local frecency boost when sorting by relevance so opened files rise to top.
                if self.sort_by == SortField::Score && !self.cfg.frequent_paths.is_empty() {
                    for h in &mut hits {
                        h.score += self.cfg.frecency_bonus(&h.full_path);
                    }
                    hits.sort_unstable_by(|a, b| match self.sort_order {
                        SortOrder::Desc => b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)),
                        SortOrder::Asc => a.score.cmp(&b.score).then_with(|| a.name.cmp(&b.name)),
                    });
                }
                self.hits = hits;
                self.stats = resp.stats;
                if reset_view {
                    self.selected = 0;
                    self.anchor = 0;
                    self.multi_sel.clear();
                    self.hovered_row = None;
                    self.scroll = 0;
                } else {
                    if let Some(pp) = prev_path {
                        if let Some(pos) = self.hits.iter().position(|h| h.full_path == pp) {
                            self.selected = pos;
                        } else {
                            self.selected = self.selected.min(self.hits.len().saturating_sub(1));
                        }
                    } else {
                        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
                    }
                    let max_scroll = self.hits.len().saturating_sub(self.visible_rows());
                    self.scroll = prev_scroll.min(max_scroll);
                    self.multi_sel.retain(|&i| i < self.hits.len());
                }
                self.populate_visible_sizes();
                self.sync_preview();
            }
            Err(e) => {
                self.hits.clear();
                self.multi_sel.clear();
                self.preview_path.clear();
                self.preview_content = PreviewContent::Empty;
                self.status_notice = Some(e);
            }
        }
        self.invalidate();
    }

    fn sync_preview(&mut self) {
        if !self.cfg.show_preview {
            return;
        }
        let Some(hit) = self.hits.get(self.selected) else {
            self.preview_path.clear();
            self.preview_content = PreviewContent::Empty;
            return;
        };
        if hit.full_path == self.preview_path {
            return;
        }
        let path = hit.full_path.clone();
        let is_dir = hit.is_dir;
        if let Some(rt) = self.ensure_render_target() {
            let base_rt: ID2D1RenderTarget = rt.cast().unwrap();
            self.preview_content = load_preview(&base_rt, &path, is_dir);
            self.preview_path = path;
        }
    }

    fn populate_visible_sizes(&mut self) {
        let vis = self.visible_rows().max(1);
        let start = self.scroll.min(self.hits.len());
        let end = (start + vis + 2).min(self.hits.len());
        for hit in &mut self.hits[start..end] {
            if ((!hit.is_dir && hit.size == 0) || hit.mtime_secs <= 0)
                && let Ok(meta) = std::fs::metadata(&hit.full_path)
            {
                if !hit.is_dir && hit.size == 0 {
                    hit.size = meta.len();
                }
                if hit.mtime_secs <= 0
                    && let Ok(mod_t) = meta.modified()
                    && let Ok(dur) = mod_t.duration_since(std::time::UNIX_EPOCH)
                {
                    hit.mtime_secs = dur.as_secs() as i64;
                }
            }
        }
    }

    fn start_background_reindex(&mut self) {
        if self.indexing {
            return;
        }
        self.indexing = true;
        self.status_notice = Some("Indexing drives...".to_owned());
        self.invalidate();

        let out_path = self.index_path.clone();
        let slot = Arc::clone(&self.pending_index);
        let hwnd_raw = self.hwnd.0 as usize;

        std::thread::spawn(move || {
            let res = build_index_for_targets(&[], &out_path)
                .map(|_| out_path)
                .map_err(|e| e.to_string());
            if let Ok(mut g) = slot.lock() {
                *g = Some(res);
            }
            unsafe {
                let _ = PostMessageW(HWND(hwnd_raw as _), WM_INDEX_READY, WPARAM(0), LPARAM(0));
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
        let hwnd_raw = self.hwnd.0 as usize;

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
                        let _ =
                            PostMessageW(HWND(hwnd_raw as _), WM_USN_DELTA, WPARAM(0), LPARAM(0));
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
                        self.status_notice = Some("Index updated".to_owned());
                    }
                    Err(e) => self.status_notice = Some(format!("Open error: {e}")),
                },
                Err(e) => self.status_notice = Some(format!("Index failed: {e}")),
            }
        }
        self.invalidate();
    }

    fn start_update_check(&mut self) {
        self.status_notice = Some("Checking GitHub releases...".to_owned());
        self.invalidate();

        let slot = Arc::clone(&self.pending_update);
        let hwnd_raw = self.hwnd.0 as usize;
        let repo = resolve_repo(None);

        std::thread::spawn(move || {
            let res = check_for_update(&repo, VERSION).map_err(|e| e.to_string());
            if let Ok(mut g) = slot.lock() {
                *g = Some(UpdateJobResult::Checked(res));
            }
            unsafe {
                let _ = PostMessageW(HWND(hwnd_raw as _), WM_UPDATE_READY, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn start_update_install(&mut self) {
        let Some(release) = self.available_release.clone() else {
            return;
        };
        self.status_notice = Some(format!("Downloading {}...", release.tag_name));
        self.invalidate();

        let slot = Arc::clone(&self.pending_update);
        let hwnd_raw = self.hwnd.0 as usize;
        std::thread::spawn(move || {
            let outcome = std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|exe| {
                    download_and_install(&release, "flint.exe", &exe, false)
                        .map(|o| format!("Updated to v{}. Restart FLINT to apply.", o.version))
                        .map_err(|e| e.to_string())
                });
            if let Ok(mut g) = slot.lock() {
                *g = Some(UpdateJobResult::Installed(outcome));
            }
            unsafe {
                let _ = PostMessageW(HWND(hwnd_raw as _), WM_UPDATE_READY, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn finish_update_job(&mut self) {
        let res = self.pending_update.lock().ok().and_then(|mut g| g.take());
        match res {
            Some(UpdateJobResult::Checked(Ok(UpdateCheck::UpToDate { current, .. }))) => {
                self.status_notice = Some(format!("Up to date (v{current})"));
            }
            Some(UpdateJobResult::Checked(Ok(UpdateCheck::Available { release, .. }))) => {
                self.status_notice = Some(format!(
                    "Update {} available (Settings -> Install Update)",
                    release.tag_name
                ));
                self.available_release = Some(release);
            }
            Some(UpdateJobResult::Checked(Err(e))) => {
                self.status_notice = Some(format!("Update check failed: {e}"));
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
        self.cancel_rename();
        self.mode = match self.mode {
            ViewMode::Compact => ViewMode::Table,
            ViewMode::Table => ViewMode::Compact,
        };
        self.cfg.start_in_table = self.mode == ViewMode::Table;
        self.cfg.save();
        self.resize_for_mode();
        self.run_search_preserve_view();
    }

    fn toggle_preview(&mut self) {
        self.cfg.show_preview = !self.cfg.show_preview;
        self.cfg.save();
        if self.cfg.show_preview && self.mode == ViewMode::Compact {
            self.mode = ViewMode::Table;
            self.cfg.start_in_table = true;
            self.resize_for_mode();
        }
        self.sync_preview();
        self.invalidate();
    }

    fn resize_for_mode(&mut self) {
        let (w_dip, h_dip) = match self.mode {
            ViewMode::Compact => (720.0, 440.0),
            ViewMode::Table => (1160.0, 680.0),
        };
        let w = self.px(w_dip);
        let h = self.px(h_dip);
        let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let x = (sw - w) / 2;
        let y = match self.mode {
            ViewMode::Compact => (sh - h) / 3,
            ViewMode::Table => (sh - h) / 2,
        }
        .max(24);
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, w, h, SWP_NOZORDER);
        }
        self.layout_edit();
        self.invalidate();
    }

    fn layout_edit(&self) {
        if self.edit_hwnd.is_invalid() {
            return;
        }
        let (w_dip, _) = self.client_dip();
        let right_reserve = if self.query.is_empty() { 148.0 } else { 180.0 };
        let x = self.px(44.0);
        let y = self.px(14.0);
        let w = self.px((w_dip - 44.0 - right_reserve).max(120.0));
        let h = self.px(26.0);
        unsafe {
            let _ = SetWindowPos(self.edit_hwnd, None, x, y, w, h, SWP_NOZORDER);
        }
    }

    fn show_and_focus(&mut self) {
        self.visible = true;
        self.sync_preview();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(self.edit_hwnd);
            let len = GetWindowTextLengthW(self.edit_hwnd) as usize;
            SendMessageW(
                self.edit_hwnd,
                0x00B1, /* EM_SETSEL: caret at end cleanly without blue selection block */
                WPARAM(len),
                LPARAM(len as isize),
            );
        }
        self.invalidate();
    }

    fn hide_and_trim_ram(&mut self) {
        self.cancel_rename();
        if !self.query.is_empty() {
            self.cfg.record_recent(&self.query);
            self.cfg.save();
        }
        self.visible = false;
        // Release Direct2D software framebuffer & WIC preview bitmaps while hidden in tray.
        // Recreates automatically in ~2 ms when summoned via Alt+Space.
        self.discard_render_target();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        let _ = trim_working_set();
    }

    fn selected_indices(&self) -> Vec<usize> {
        if self.multi_sel.is_empty() {
            if self.selected < self.hits.len() {
                vec![self.selected]
            } else {
                Vec::new()
            }
        } else {
            self.multi_sel
                .iter()
                .copied()
                .filter(|&i| i < self.hits.len())
                .collect()
        }
    }

    fn move_selection(&mut self, delta: isize, extend: bool) {
        if self.hits.is_empty() {
            return;
        }
        let max_idx = self.hits.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max_idx as isize) as usize;
        if extend {
            let lo = self.anchor.min(next);
            let hi = self.anchor.max(next);
            self.multi_sel.clear();
            for i in lo..=hi {
                self.multi_sel.insert(i);
            }
        } else {
            self.anchor = next;
            self.multi_sel.clear();
        }
        self.selected = next;
        let vis = self.visible_rows().max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
        self.populate_visible_sizes();
        self.sync_preview();
        self.invalidate();
    }

    fn clear_query(&mut self) {
        self.query.clear();
        let empty = wide_null("");
        unsafe {
            let _ = SetWindowTextW(self.edit_hwnd, PCWSTR(empty.as_ptr()));
        }
        self.layout_edit();
        self.run_search();
    }

    fn set_query_text(&mut self, text: &str) {
        self.query = text.to_owned();
        let w = wide_null(text);
        unsafe {
            let _ = SetWindowTextW(self.edit_hwnd, PCWSTR(w.as_ptr()));
            SendMessageW(
                self.edit_hwnd,
                0x00B1,
                WPARAM(text.len()),
                LPARAM(text.len() as isize),
            );
        }
        self.layout_edit();
        self.run_search();
    }

    fn execute_selected(&mut self, reveal: bool) {
        let Some(hit) = self.hits.get(self.selected) else {
            return;
        };
        let path = hit.full_path.clone();
        self.cfg.record_recent(&self.query);
        self.cfg.record_open(&path);
        self.cfg.save();
        if reveal {
            reveal_in_explorer(self.hwnd, &path);
        } else {
            open_path(self.hwnd, &path);
        }
        if self.mode == ViewMode::Compact {
            self.hide_and_trim_ram();
        }
    }

    fn copy_selected_paths(&mut self, names_only: bool, parents_only: bool) {
        let idxs = self.selected_indices();
        if idxs.is_empty() {
            return;
        }
        let joined = idxs
            .iter()
            .filter_map(|&i| self.hits.get(i))
            .map(|h| {
                if names_only {
                    h.name.as_str()
                } else if parents_only {
                    h.parent_path.as_str()
                } else {
                    h.full_path.as_str()
                }
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        if copy_to_clipboard(self.hwnd, &joined) {
            self.status_notice = Some(if idxs.len() == 1 {
                "Copied to clipboard".to_owned()
            } else {
                format!("Copied {} items", idxs.len())
            });
            self.invalidate();
        }
    }

    fn delete_selected(&mut self) {
        let idxs = self.selected_indices();
        let paths: Vec<String> = idxs
            .iter()
            .filter_map(|&i| self.hits.get(i).map(|h| h.full_path.clone()))
            .collect();
        if paths.is_empty() {
            return;
        }
        if delete_to_recycle_bin(self.hwnd, &paths) {
            if let Some(ref mut idx) = self.index {
                for p in &paths {
                    idx.delta.record_delete_path(p);
                }
            }
            self.status_notice = Some(if paths.len() == 1 {
                "Moved to Recycle Bin".to_owned()
            } else {
                format!("Moved {} items to Recycle Bin", paths.len())
            });
            self.multi_sel.clear();
            self.run_search_preserve_view();
        }
    }

    fn begin_rename(&mut self) {
        self.cancel_rename();
        let Some(hit) = self.hits.get(self.selected) else {
            return;
        };
        if self.selected < self.scroll || self.selected >= self.scroll + self.visible_rows() {
            return;
        }
        let row_i = (self.selected - self.scroll) as f32;
        let y_dip = self.list_top() + row_i * self.row_height() + 2.0;
        let h_dip = (self.row_height() - 4.0).min(28.0);
        let x_dip = 38.0;
        let w_dip = if self.mode == ViewMode::Table {
            (self.col_splits[0] - x_dip - 8.0).max(160.0)
        } else {
            let (cw, _) = self.client_dip();
            (cw - 140.0).max(200.0)
        };

        let hit_name = hit.name.clone();
        let hit_is_dir = hit.is_dir;
        let name_w = wide_null(&hit_name);
        let edit_w = wide_null("EDIT");
        let r_hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                Default::default(),
                PCWSTR(edit_w.as_ptr()),
                PCWSTR(name_w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                self.px(x_dip),
                self.px(y_dip),
                self.px(w_dip),
                self.px(h_dip),
                self.hwnd,
                HMENU(RENAME_EDIT_ID as _),
                hinst,
                None,
            )
            .ok()
        };
        if let Some(rh) = r_hwnd {
            let ptr = self as *mut AppState as isize;
            unsafe {
                SendMessageW(rh, WM_SETFONT, WPARAM(self.edit_font.0 as usize), LPARAM(1));
                SetWindowLongPtrW(rh, GWLP_USERDATA, ptr);
                self.orig_rename_proc =
                    SetWindowLongPtrW(rh, GWLP_WNDPROC, rename_subclass_proc as *const () as isize);
                let _ = SetFocus(rh);
                // Select stem only (leave extension unselected for fast renaming)
                let stem_end = hit_name
                    .rfind('.')
                    .filter(|&d| !hit_is_dir && d > 0)
                    .unwrap_or(hit_name.len());
                SendMessageW(rh, 0x00B1, WPARAM(0), LPARAM(stem_end as isize));
            }
            self.rename_hwnd = Some(rh);
            self.rename_target_idx = Some(self.selected);
        }
    }

    fn commit_rename(&mut self) {
        let (Some(rh), Some(idx_pos)) = (self.rename_hwnd, self.rename_target_idx) else {
            return;
        };
        let new_name = read_edit_text(rh).trim().to_owned();
        self.cancel_rename();
        let Some(hit) = self.hits.get(idx_pos) else {
            return;
        };
        if new_name.is_empty() || new_name == hit.name {
            return;
        }
        if new_name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            self.status_notice = Some("Filename contains invalid characters".to_owned());
            self.invalidate();
            return;
        }
        let old_path = PathBuf::from(&hit.full_path);
        let new_path = Path::new(&hit.parent_path).join(&new_name);
        match std::fs::rename(&old_path, &new_path) {
            Ok(()) => {
                let is_dir = hit.is_dir;
                let size = hit.size;
                let mtime = hit.mtime_secs;
                let old_s = old_path.to_string_lossy().into_owned();
                let new_s = new_path.to_string_lossy().into_owned();
                if let Some(ref mut idx) = self.index {
                    idx.delta.record_delete_path(&old_s);
                    let ext_lower = extract_extension(&new_name, is_dir).unwrap_or_default();
                    idx.delta.record_add(DeltaEntry {
                        full_path: new_s,
                        name: new_name.clone(),
                        ext_lower,
                        is_dir,
                        size,
                        mtime_secs: mtime,
                    });
                }
                self.status_notice = Some(format!("Renamed to {new_name}"));
                self.run_search_preserve_view();
            }
            Err(e) => {
                self.status_notice = Some(format!("Rename failed: {e}"));
                self.invalidate();
            }
        }
    }

    fn cancel_rename(&mut self) {
        if let Some(rh) = self.rename_hwnd.take() {
            self.rename_target_idx = None;
            unsafe {
                let _ = DestroyWindow(rh);
                let _ = SetFocus(self.edit_hwnd);
            }
        }
    }

    fn export_results(&mut self) {
        if self.hits.is_empty() {
            return;
        }
        let Some(path) = pick_export_path(self.hwnd) else {
            return;
        };
        let is_csv = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"));
        let mut out = String::new();
        if is_csv {
            out.push_str("Name,Path,Size,Modified,IsDir\r\n");
            for h in &self.hits {
                out.push_str(&format!(
                    "\"{}\",\"{}\",{},{},{}\r\n",
                    h.name.replace('"', "\"\""),
                    h.parent_path.replace('"', "\"\""),
                    h.size,
                    format_local_date(h.mtime_secs),
                    h.is_dir
                ));
            }
        } else {
            for h in &self.hits {
                out.push_str(&h.full_path);
                out.push_str("\r\n");
            }
        }
        match std::fs::write(&path, out) {
            Ok(()) => {
                self.status_notice =
                    Some(format!("Exported {} items", format_count(self.hits.len())));
            }
            Err(e) => {
                self.status_notice = Some(format!("Export failed: {e}"));
            }
        }
        self.invalidate();
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn paint(&mut self) {
        let Some(rt) = self.ensure_render_target() else {
            return;
        };
        let (w, h) = self.client_dip();
        let t = self.theme;
        let base_rt: ID2D1RenderTarget = rt.cast().unwrap();

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&t.content_bg));

            let Ok(brush) = base_rt.CreateSolidColorBrush(&t.header_bg, None) else {
                let _ = rt.EndDraw(None, None);
                return;
            };

            // 1. Translucent Mica header band
            let header_h = self.header_height();
            fill_rect(&rt, &brush, 0.0, 0.0, w, header_h, t.header_bg);

            // Solid crisp content surface below header
            let status_top = h - self.status_height();
            fill_rect(&rt, &brush, 0.0, header_h, w, status_top, t.content_bg);
            fill_rect(&rt, &brush, 0.0, status_top, w, h, t.status_bg);

            // Vector magnifying glass icon inside search header (left of EDIT box)
            draw_search_icon(
                &rt,
                &brush,
                22.0,
                26.0,
                t.text_muted,
                self.stroke_round.as_ref(),
            );

            // Subtle top-right flat icon buttons (Clear, Bookmark, Preview, Mode, Settings)
            self.btn_rects.clear();
            let mut bx = w - 12.0;
            let btns = [
                (HeaderBtn::Settings, 28.0),
                (HeaderBtn::Mode, 28.0),
                (HeaderBtn::Preview, 28.0),
                (HeaderBtn::Bookmark, 28.0),
            ];
            for (kind, bw) in btns {
                let r = D2D_RECT_F {
                    left: bx - bw,
                    top: 12.0,
                    right: bx,
                    bottom: 40.0,
                };
                let active = (kind == HeaderBtn::Preview && self.cfg.show_preview)
                    || (kind == HeaderBtn::Mode && self.mode == ViewMode::Table)
                    || (kind == HeaderBtn::Bookmark && self.cfg.is_bookmarked(&self.query));
                if self.hovered_btn == Some(kind) || active {
                    fill_round_rect(
                        &rt,
                        &brush,
                        r,
                        5.0,
                        if active {
                            t.selected_bg
                        } else {
                            t.button_hover
                        },
                    );
                }
                let cx = (r.left + r.right) * 0.5;
                let cy = (r.top + r.bottom) * 0.5;
                let ic = if active {
                    t.focus_accent
                } else {
                    t.text_secondary
                };
                match kind {
                    HeaderBtn::Settings => {
                        draw_settings_icon(&rt, &brush, cx, cy, ic, self.stroke_round.as_ref())
                    }
                    HeaderBtn::Mode => draw_mode_icon(
                        &rt,
                        &brush,
                        cx,
                        cy,
                        self.mode == ViewMode::Table,
                        ic,
                        self.stroke_round.as_ref(),
                    ),
                    HeaderBtn::Preview => {
                        draw_preview_icon(&rt, &brush, cx, cy, ic, self.stroke_round.as_ref())
                    }
                    HeaderBtn::Bookmark => draw_star_icon(
                        &rt,
                        &brush,
                        cx,
                        cy,
                        self.cfg.is_bookmarked(&self.query),
                        ic,
                        self.stroke_round.as_ref(),
                    ),
                    HeaderBtn::Clear => {}
                }
                self.btn_rects.push((r, kind));
                bx -= bw + 4.0;
            }
            if !self.query.is_empty() {
                let r = D2D_RECT_F {
                    left: bx - 26.0,
                    top: 12.0,
                    right: bx,
                    bottom: 40.0,
                };
                if self.hovered_btn == Some(HeaderBtn::Clear) {
                    fill_round_rect(&rt, &brush, r, 5.0, t.button_hover);
                }
                draw_close_icon(
                    &rt,
                    &brush,
                    (r.left + r.right) * 0.5,
                    (r.top + r.bottom) * 0.5,
                    t.text_secondary,
                    self.stroke_round.as_ref(),
                );
                self.btn_rects.push((r, HeaderBtn::Clear));
            }

            // Quiet underlined filter tabs in Table mode (zero SaaS pill boxes!)
            self.tab_rects.clear();
            if self.mode == ViewMode::Table {
                let mut tx = 18.0;
                for preset in FilterPreset::ALL {
                    let tw = match preset {
                        FilterPreset::All => 36.0,
                        FilterPreset::Files => 44.0,
                        FilterPreset::Folders => 60.0,
                        FilterPreset::Code => 48.0,
                        FilterPreset::Docs => 46.0,
                    };
                    let tr = D2D_RECT_F {
                        left: tx,
                        top: 52.0,
                        right: tx + tw,
                        bottom: 84.0,
                    };
                    let active = self.preset == preset;
                    draw_text_fmt(
                        &rt,
                        &self.fmt_small,
                        &brush,
                        preset.label(),
                        tr,
                        if active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        },
                    );
                    if active {
                        fill_rect(
                            &rt,
                            &brush,
                            tx + 2.0,
                            82.0,
                            tx + tw - 8.0,
                            84.0,
                            t.focus_accent,
                        );
                    }
                    self.tab_rects.push((tr, preset));
                    tx += tw + 12.0;
                }
            }

            // Hairline divider separating header from list
            fill_rect(&rt, &brush, 0.0, header_h - 1.0, w, header_h, t.divider);

            // Compute split between result list & optional Preview Pane
            let pv_w = self.preview_width(w);
            let list_right = w - pv_w;
            let list_top = self.list_top();
            let row_h = self.row_height();
            let scroll_w = 12.0;
            let content_right = list_right - scroll_w;

            // Table column headers (with resizable splits!)
            let date_w = 138.0;
            let size_w = 88.0;
            let usable = (content_right - 16.0 - date_w - size_w).max(160.0);
            let name_w = (usable * self.cfg.name_col_ratio).clamp(110.0, usable - 90.0);
            let c0 = 12.0;
            let c1 = c0 + name_w;
            let c2 = (content_right - date_w - size_w - 8.0).max(c1 + 90.0);
            let c3 = c2 + size_w;
            self.col_splits = [c1, c2];

            if self.mode == ViewMode::Table {
                fill_rect(
                    &rt,
                    &brush,
                    0.0,
                    header_h,
                    list_right,
                    list_top,
                    t.surface_alt,
                );
                fill_rect(
                    &rt,
                    &brush,
                    0.0,
                    list_top - 1.0,
                    list_right,
                    list_top,
                    t.divider,
                );

                let cols = [
                    ("Name", c0, c1, SortField::Name, false),
                    ("Path", c1, c2, SortField::Path, false),
                    ("Size", c2, c3, SortField::Size, true),
                    (
                        "Modified",
                        c3,
                        content_right - 6.0,
                        SortField::DateModified,
                        false,
                    ),
                ];
                for (i, (title, x0, x1, field, right_align)) in cols.into_iter().enumerate() {
                    let crc = D2D_RECT_F {
                        left: x0,
                        top: header_h,
                        right: x1,
                        bottom: list_top,
                    };
                    self.col_rects[i] = (crc, field);
                    let label = if self.sort_by == field {
                        if self.sort_order == SortOrder::Asc {
                            format!("{title}  ↑")
                        } else {
                            format!("{title}  ↓")
                        }
                    } else {
                        title.to_owned()
                    };
                    let fmt = if right_align {
                        &self.fmt_small_right
                    } else {
                        &self.fmt_small
                    };
                    draw_text_fmt(
                        &rt,
                        fmt,
                        &brush,
                        &label,
                        D2D_RECT_F {
                            left: x0 + 6.0,
                            right: x1 - 6.0,
                            ..crc
                        },
                        if self.sort_by == field {
                            t.text_primary
                        } else {
                            t.text_secondary
                        },
                    );
                    if i < 3 {
                        fill_rect(
                            &rt,
                            &brush,
                            x1,
                            header_h + 6.0,
                            x1 + 1.0,
                            list_top - 6.0,
                            t.divider,
                        );
                    }
                }
            }

            // Virtualized result rows
            let vis = self.visible_rows();
            if self.index.is_none() {
                let msg = if self.indexing {
                    "Indexing drives..."
                } else {
                    "No index found. Press Ctrl+R to index your drives."
                };
                draw_text_fmt(
                    &rt,
                    &self.fmt_name,
                    &brush,
                    msg,
                    D2D_RECT_F {
                        left: 20.0,
                        top: list_top + 20.0,
                        right: content_right - 16.0,
                        bottom: list_top + 52.0,
                    },
                    t.text_secondary,
                );
            } else if self.hits.is_empty() {
                draw_text_fmt(
                    &rt,
                    &self.fmt_name,
                    &brush,
                    "No matching items.",
                    D2D_RECT_F {
                        left: 20.0,
                        top: list_top + 20.0,
                        right: content_right - 16.0,
                        bottom: list_top + 52.0,
                    },
                    t.text_muted,
                );
            } else {
                for i in 0..vis {
                    let hit_idx = self.scroll + i;
                    let Some(hit) = self.hits.get(hit_idx) else {
                        break;
                    };
                    let y = list_top + i as f32 * row_h;
                    if y + row_h > status_top {
                        break;
                    }
                    let is_sel = hit_idx == self.selected || self.multi_sel.contains(&hit_idx);
                    let is_hov = self.hovered_row == Some(hit_idx);
                    let row_rc = D2D_RECT_F {
                        left: 6.0,
                        top: y + 1.0,
                        right: content_right - 2.0,
                        bottom: y + row_h - 1.0,
                    };
                    if is_sel {
                        fill_round_rect(&rt, &brush, row_rc, 4.0, t.selected_bg);
                    } else if is_hov {
                        fill_round_rect(&rt, &brush, row_rc, 4.0, t.hover_bg);
                    }

                    // Authentic Windows shell icon (16x16)
                    let icon_y = y + (row_h - 16.0) * 0.5;
                    if let Some(ico) = self.icons.get_or_load(&base_rt, &hit.name, hit.is_dir) {
                        let dst = D2D_RECT_F {
                            left: c0 + 4.0,
                            top: icon_y,
                            right: c0 + 20.0,
                            bottom: icon_y + 16.0,
                        };
                        rt.DrawBitmap(
                            &ico,
                            Some(&dst),
                            1.0,
                            windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }

                    let size_label = if hit.is_dir && hit.size == 0 {
                        "—".to_owned()
                    } else {
                        format_bytes(hit.size)
                    };

                    if self.mode == ViewMode::Compact {
                        let name_rc = D2D_RECT_F {
                            left: c0 + 28.0,
                            top: y + 4.0,
                            right: content_right - 96.0,
                            bottom: y + 23.0,
                        };
                        draw_highlighted_layout(
                            &rt,
                            &self.dw_factory,
                            &self.fmt_name,
                            &brush,
                            &hit.name,
                            &self.highlight_terms,
                            name_rc,
                            t.text_primary,
                            t.match_text,
                            t.match_bg,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_sub,
                            &brush,
                            &hit.parent_path,
                            D2D_RECT_F {
                                left: c0 + 28.0,
                                top: y + 22.0,
                                right: content_right - 96.0,
                                bottom: y + row_h - 4.0,
                            },
                            t.text_muted,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_mono_right,
                            &brush,
                            &size_label,
                            D2D_RECT_F {
                                left: content_right - 92.0,
                                top: y,
                                right: content_right - 10.0,
                                bottom: y + row_h,
                            },
                            t.text_secondary,
                        );
                    } else {
                        draw_highlighted_layout(
                            &rt,
                            &self.dw_factory,
                            &self.fmt_name,
                            &brush,
                            &hit.name,
                            &self.highlight_terms,
                            D2D_RECT_F {
                                left: c0 + 26.0,
                                top: y,
                                right: c1 - 8.0,
                                bottom: y + row_h,
                            },
                            t.text_primary,
                            t.match_text,
                            t.match_bg,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_sub,
                            &brush,
                            &hit.parent_path,
                            D2D_RECT_F {
                                left: c1 + 6.0,
                                top: y,
                                right: c2 - 8.0,
                                bottom: y + row_h,
                            },
                            t.text_muted,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_mono_right,
                            &brush,
                            &size_label,
                            D2D_RECT_F {
                                left: c2 + 4.0,
                                top: y,
                                right: c3 - 6.0,
                                bottom: y + row_h,
                            },
                            t.text_secondary,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_mono,
                            &brush,
                            &format_local_date(hit.mtime_secs),
                            D2D_RECT_F {
                                left: c3 + 6.0,
                                top: y,
                                right: content_right - 8.0,
                                bottom: y + row_h,
                            },
                            t.text_muted,
                        );
                    }
                }
            }

            // Interactive Scrollbar (track + draggable thumb)
            self.scroll_track_rect = zero_d2d_rect();
            self.scroll_thumb_rect = zero_d2d_rect();
            if self.hits.len() > vis && vis > 0 {
                let track = D2D_RECT_F {
                    left: list_right - scroll_w,
                    top: list_top,
                    right: list_right,
                    bottom: status_top,
                };
                self.scroll_track_rect = track;
                fill_rect(
                    &rt,
                    &brush,
                    track.left,
                    track.top,
                    track.right,
                    track.bottom,
                    t.scroll_track,
                );
                let track_h = (track.bottom - track.top - 8.0).max(24.0);
                let thumb_h =
                    (track_h * (vis as f32 / self.hits.len() as f32)).clamp(28.0, track_h);
                let max_scroll = (self.hits.len() - vis).max(1);
                let ratio = (self.scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
                let ty = track.top + 4.0 + (track_h - thumb_h) * ratio;
                let is_active =
                    self.hover_scroll_thumb || matches!(self.drag, DragState::Scrollbar { .. });
                let thumb_w = if is_active { 7.0 } else { 4.0 };
                let thumb = D2D_RECT_F {
                    left: track.right - 2.0 - thumb_w,
                    top: ty,
                    right: track.right - 2.0,
                    bottom: ty + thumb_h,
                };
                self.scroll_thumb_rect = thumb;
                fill_round_rect(
                    &rt,
                    &brush,
                    thumb,
                    thumb_w * 0.5,
                    if is_active {
                        t.scroll_thumb_hover
                    } else {
                        t.scroll_thumb
                    },
                );
            }

            // Optional Right-Side Preview Pane (`Ctrl+P`)
            if pv_w > 0.0 {
                let px0 = list_right;
                fill_rect(&rt, &brush, px0, header_h, w, status_top, t.preview_bg);
                fill_rect(&rt, &brush, px0, header_h, px0 + 1.0, status_top, t.divider);
                let pad = 16.0;
                let inner_r = w - pad;

                match &self.preview_content {
                    PreviewContent::Empty => {
                        draw_text_fmt(
                            &rt,
                            &self.fmt_sub,
                            &brush,
                            "Select an item to preview.",
                            D2D_RECT_F {
                                left: px0 + pad,
                                top: header_h + 20.0,
                                right: inner_r,
                                bottom: header_h + 44.0,
                            },
                            t.text_muted,
                        );
                    }
                    PreviewContent::Text {
                        header,
                        body,
                        truncated,
                    } => {
                        draw_text_fmt(
                            &rt,
                            &self.fmt_small,
                            &brush,
                            header,
                            D2D_RECT_F {
                                left: px0 + pad,
                                top: header_h + 10.0,
                                right: inner_r,
                                bottom: header_h + 34.0,
                            },
                            t.text_primary,
                        );
                        fill_rect(
                            &rt,
                            &brush,
                            px0 + pad,
                            header_h + 38.0,
                            inner_r,
                            header_h + 39.0,
                            t.divider,
                        );
                        draw_text_fmt(
                            &rt,
                            &self.fmt_code,
                            &brush,
                            body,
                            D2D_RECT_F {
                                left: px0 + pad,
                                top: header_h + 46.0,
                                right: inner_r,
                                bottom: if *truncated {
                                    status_top - 26.0
                                } else {
                                    status_top - 10.0
                                },
                            },
                            t.text_secondary,
                        );
                        if *truncated {
                            draw_text_fmt(
                                &rt,
                                &self.fmt_sub,
                                &brush,
                                "Preview truncated (first 120 lines).",
                                D2D_RECT_F {
                                    left: px0 + pad,
                                    top: status_top - 24.0,
                                    right: inner_r,
                                    bottom: status_top - 4.0,
                                },
                                t.text_muted,
                            );
                        }
                    }
                    PreviewContent::Image {
                        header,
                        width,
                        height,
                        bitmap,
                    } => {
                        draw_text_fmt(
                            &rt,
                            &self.fmt_small,
                            &brush,
                            &format!("{header}  ({width} × {height})"),
                            D2D_RECT_F {
                                left: px0 + pad,
                                top: header_h + 10.0,
                                right: inner_r,
                                bottom: header_h + 34.0,
                            },
                            t.text_primary,
                        );
                        fill_rect(
                            &rt,
                            &brush,
                            px0 + pad,
                            header_h + 38.0,
                            inner_r,
                            header_h + 39.0,
                            t.divider,
                        );
                        let avail_w = (inner_r - (px0 + pad)).max(20.0);
                        let avail_h = (status_top - (header_h + 56.0)).max(20.0);
                        let aspect = (*width as f32 / (*height).max(1) as f32).max(0.01);
                        let (dw, dh) = if avail_w / avail_h > aspect {
                            (avail_h * aspect, avail_h)
                        } else {
                            (avail_w, avail_w / aspect)
                        };
                        let dx = px0 + pad + (avail_w - dw) * 0.5;
                        let dy = header_h + 48.0 + (avail_h - dh) * 0.5;
                        rt.DrawBitmap(
                            bitmap,
                            Some(&D2D_RECT_F {
                                left: dx,
                                top: dy,
                                right: dx + dw,
                                bottom: dy + dh,
                            }),
                            1.0,
                            windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                    PreviewContent::Info { header, lines } => {
                        draw_text_fmt(
                            &rt,
                            &self.fmt_small,
                            &brush,
                            header,
                            D2D_RECT_F {
                                left: px0 + pad,
                                top: header_h + 10.0,
                                right: inner_r,
                                bottom: header_h + 34.0,
                            },
                            t.text_primary,
                        );
                        fill_rect(
                            &rt,
                            &brush,
                            px0 + pad,
                            header_h + 38.0,
                            inner_r,
                            header_h + 39.0,
                            t.divider,
                        );
                        let mut ly = header_h + 50.0;
                        for (k, v) in lines {
                            draw_text_fmt(
                                &rt,
                                &self.fmt_sub,
                                &brush,
                                k,
                                D2D_RECT_F {
                                    left: px0 + pad,
                                    top: ly,
                                    right: px0 + pad + 72.0,
                                    bottom: ly + 22.0,
                                },
                                t.text_muted,
                            );
                            draw_text_fmt(
                                &rt,
                                &self.fmt_sub,
                                &brush,
                                v,
                                D2D_RECT_F {
                                    left: px0 + pad + 76.0,
                                    top: ly,
                                    right: inner_r,
                                    bottom: ly + 22.0,
                                },
                                t.text_primary,
                            );
                            ly += 24.0;
                        }
                    }
                }
            }

            // Quiet status bar: ONLY real match count & timing (no developer RAM billboard!)
            fill_rect(&rt, &brush, 0.0, status_top, w, status_top + 1.0, t.divider);
            let left_status = if let Some(ref note) = self.status_notice {
                note.clone()
            } else if let Some(ref idx) = self.index {
                let fuzzy_tag = if self.stats.used_fuzzy_fallback {
                    " (fuzzy)"
                } else {
                    ""
                };
                if self.query.trim().is_empty() && self.preset == FilterPreset::All {
                    format!("{} items", format_count(idx.entry_count()))
                } else {
                    let noun = if self.stats.total_matches == 1 {
                        "result"
                    } else {
                        "results"
                    };
                    format!(
                        "{} {noun} ({:.2} ms){fuzzy_tag}",
                        format_count(self.stats.total_matches),
                        self.stats.elapsed_us as f64 / 1000.0
                    )
                }
            } else {
                "No index loaded".to_owned()
            };
            draw_text_fmt(
                &rt,
                &self.fmt_sub,
                &brush,
                &left_status,
                D2D_RECT_F {
                    left: 16.0,
                    top: status_top,
                    right: w - 120.0,
                    bottom: h,
                },
                t.text_muted,
            );
            if self.multi_sel.len() > 1 {
                draw_text_fmt(
                    &rt,
                    &self.fmt_small_right,
                    &brush,
                    &format!("{} selected", self.multi_sel.len()),
                    D2D_RECT_F {
                        left: w - 120.0,
                        top: status_top,
                        right: w - 14.0,
                        bottom: h,
                    },
                    t.text_secondary,
                );
            }

            if rt.EndDraw(None, None).is_err() {
                self.discard_render_target();
            }
        }
    }
}

fn make_text_format(
    dw: &IDWriteFactory,
    face: &str,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    nowrap_ellipsis: bool,
) -> Option<IDWriteTextFormat> {
    let face_w = wide_null(face);
    let locale_w = wide_null("en-us");
    let fmt = unsafe {
        dw.CreateTextFormat(
            PCWSTR(face_w.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale_w.as_ptr()),
        )
    }
    .ok()?;
    unsafe {
        let _ = fmt.SetTextAlignment(align);
        let _ = fmt.SetParagraphAlignment(if nowrap_ellipsis {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        } else {
            windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        });
        if nowrap_ellipsis {
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            };
            if let Ok(sign) = dw.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trimming, &sign);
            }
        }
    }
    Some(fmt)
}

unsafe fn fill_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) {
    unsafe {
        brush.SetColor(&color);
        rt.FillRectangle(
            &D2D_RECT_F {
                left: l,
                top: t,
                right: r,
                bottom: b,
            },
            brush,
        );
    }
}

unsafe fn fill_round_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: D2D_RECT_F,
    radius: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) {
    unsafe {
        brush.SetColor(&color);
        rt.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect,
                radiusX: radius,
                radiusY: radius,
            },
            brush,
        );
    }
}

unsafe fn draw_text_fmt(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    rect: D2D_RECT_F,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        brush.SetColor(&color);
        rt.DrawText(
            &utf16,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

/// Renders a single ellipsized `IDWriteTextLayout` with crisp translucent highlight pills
/// drawn underneath matched characters (exact UTF-16 hit-testing, zero double-ellipsis!).
#[allow(clippy::too_many_arguments)]
unsafe fn draw_highlighted_layout(
    rt: &ID2D1HwndRenderTarget,
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    terms: &[String],
    rect: D2D_RECT_F,
    base_color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    match_text: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    match_bg: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
) {
    let max_w = (rect.right - rect.left).max(1.0);
    let max_h = (rect.bottom - rect.top).max(1.0);
    if terms.is_empty() {
        unsafe { draw_text_fmt(rt, fmt, brush, text, rect, base_color) };
        return;
    }

    let utf16: Vec<u16> = text.encode_utf16().collect();
    let Ok(layout): Result<IDWriteTextLayout, _> =
        (unsafe { dw.CreateTextLayout(&utf16, fmt, max_w, max_h) })
    else {
        unsafe { draw_text_fmt(rt, fmt, brush, text, rect, base_color) };
        return;
    };

    let ranges = find_utf16_match_ranges(text, terms);
    unsafe {
        if !ranges.is_empty() {
            brush.SetColor(&match_bg);
            for (start, len) in &ranges {
                let mut metrics = [DWRITE_HIT_TEST_METRICS::default(); 4];
                let mut actual = 0u32;
                let _ = layout.HitTestTextRange(
                    *start,
                    *len,
                    rect.left,
                    rect.top,
                    Some(&mut metrics),
                    &mut actual,
                );
                for m in &metrics[..actual.min(4) as usize] {
                    if m.left < rect.right {
                        let mr = D2D_RECT_F {
                            left: m.left - 1.5,
                            top: m.top + 3.0,
                            right: (m.left + m.width + 1.5).min(rect.right),
                            bottom: (m.top + m.height - 3.0).max(m.top + 4.0),
                        };
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: mr,
                                radiusX: 3.0,
                                radiusY: 3.0,
                            },
                            brush,
                        );
                    }
                }
                let _ = layout.SetFontWeight(
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE {
                        startPosition: *start,
                        length: *len,
                    },
                );
            }
            brush.SetColor(&match_text);
        } else {
            brush.SetColor(&base_color);
        }

        rt.DrawTextLayout(
            D2D_POINT_2F {
                x: rect.left,
                y: rect.top,
            },
            &layout,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
}

/// Maps contiguous (or fuzzy subsequence) matches to `(utf16_start, utf16_len)` ranges.
fn find_utf16_match_ranges(text: &str, terms: &[String]) -> Vec<(u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut hi = vec![false; chars.len()];
    let folded: Vec<char> = chars
        .iter()
        .map(|&c| {
            if c == '\u{0130}' {
                'i'
            } else {
                c.to_lowercase().next().unwrap_or(c)
            }
        })
        .collect();

    for term in terms {
        let tc: Vec<char> = term.chars().collect();
        if tc.is_empty() || tc.len() > folded.len() {
            continue;
        }
        let mut found = false;
        let mut s = 0usize;
        while s + tc.len() <= folded.len() {
            if folded[s..s + tc.len()] == tc[..] {
                for slot in &mut hi[s..s + tc.len()] {
                    *slot = true;
                }
                found = true;
                s += tc.len();
            } else {
                s += 1;
            }
        }
        if !found {
            let mut ti = 0usize;
            let mut matched_idx = Vec::with_capacity(tc.len());
            for (ci, &ch) in folded.iter().enumerate() {
                if ti < tc.len() && ch == tc[ti] {
                    matched_idx.push(ci);
                    ti += 1;
                }
            }
            if ti == tc.len() {
                for ci in matched_idx {
                    hi[ci] = true;
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut u16_pos = 0u32;
    let mut i = 0usize;
    while i < chars.len() {
        let c_len = chars[i].len_utf16() as u32;
        if hi[i] {
            let start = u16_pos;
            let mut run_len = 0u32;
            while i < chars.len() && hi[i] {
                run_len += chars[i].len_utf16() as u32;
                i += 1;
            }
            out.push((start, run_len));
            u16_pos += run_len;
        } else {
            u16_pos += c_len;
            i += 1;
        }
    }
    out
}

// --- Crisp 1.3px Vector Header Icons (Direct2D primitives, zero external assets) ---

unsafe fn draw_search_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        rt.DrawEllipse(
            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: cx - 1.5,
                    y: cy - 1.5,
                },
                radiusX: 5.5,
                radiusY: 5.5,
            },
            brush,
            1.4,
            stroke,
        );
        rt.DrawLine(
            D2D_POINT_2F {
                x: cx + 2.6,
                y: cy + 2.6,
            },
            D2D_POINT_2F {
                x: cx + 6.5,
                y: cy + 6.5,
            },
            brush,
            1.4,
            stroke,
        );
    }
}

unsafe fn draw_close_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        rt.DrawLine(
            D2D_POINT_2F {
                x: cx - 4.0,
                y: cy - 4.0,
            },
            D2D_POINT_2F {
                x: cx + 4.0,
                y: cy + 4.0,
            },
            brush,
            1.4,
            stroke,
        );
        rt.DrawLine(
            D2D_POINT_2F {
                x: cx + 4.0,
                y: cy - 4.0,
            },
            D2D_POINT_2F {
                x: cx - 4.0,
                y: cy + 4.0,
            },
            brush,
            1.4,
            stroke,
        );
    }
}

unsafe fn draw_preview_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        let r = D2D_RECT_F {
            left: cx - 6.5,
            top: cy - 5.0,
            right: cx + 6.5,
            bottom: cy + 5.0,
        };
        rt.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 1.5,
                radiusY: 1.5,
            },
            brush,
            1.25,
            stroke,
        );
        rt.DrawLine(
            D2D_POINT_2F {
                x: cx + 1.5,
                y: cy - 5.0,
            },
            D2D_POINT_2F {
                x: cx + 1.5,
                y: cy + 5.0,
            },
            brush,
            1.25,
            stroke,
        );
    }
}

unsafe fn draw_mode_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    is_table: bool,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        if is_table {
            // 3 stacked horizontal lines (Table view active)
            for dy in [-4.0f32, 0.0, 4.0] {
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - 6.0,
                        y: cy + dy,
                    },
                    D2D_POINT_2F {
                        x: cx + 6.0,
                        y: cy + dy,
                    },
                    brush,
                    1.3,
                    stroke,
                );
            }
        } else {
            // Expand arrow outline box (click to expand to Table)
            let r = D2D_RECT_F {
                left: cx - 6.0,
                top: cy - 5.0,
                right: cx + 6.0,
                bottom: cy + 5.0,
            };
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: 1.5,
                    radiusY: 1.5,
                },
                brush,
                1.25,
                stroke,
            );
            rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - 6.0,
                    y: cy - 1.5,
                },
                D2D_POINT_2F {
                    x: cx + 6.0,
                    y: cy - 1.5,
                },
                brush,
                1.1,
                stroke,
            );
        }
    }
}

unsafe fn draw_star_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    filled: bool,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        let pts = [
            D2D_POINT_2F { x: cx, y: cy - 6.0 },
            D2D_POINT_2F {
                x: cx + 1.8,
                y: cy - 1.8,
            },
            D2D_POINT_2F {
                x: cx + 6.2,
                y: cy - 1.5,
            },
            D2D_POINT_2F {
                x: cx + 2.8,
                y: cy + 1.4,
            },
            D2D_POINT_2F {
                x: cx + 3.9,
                y: cy + 5.8,
            },
            D2D_POINT_2F { x: cx, y: cy + 3.4 },
            D2D_POINT_2F {
                x: cx - 3.9,
                y: cy + 5.8,
            },
            D2D_POINT_2F {
                x: cx - 2.8,
                y: cy + 1.4,
            },
            D2D_POINT_2F {
                x: cx - 6.2,
                y: cy - 1.5,
            },
            D2D_POINT_2F {
                x: cx - 1.8,
                y: cy - 1.8,
            },
        ];
        for i in 0..pts.len() {
            rt.DrawLine(pts[i], pts[(i + 1) % pts.len()], brush, 1.15, stroke);
        }
        if filled {
            rt.FillEllipse(
                &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 2.2,
                    radiusY: 2.2,
                },
                brush,
            );
        }
    }
}

unsafe fn draw_settings_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        rt.DrawEllipse(
            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 4.0,
                radiusY: 4.0,
            },
            brush,
            1.3,
            stroke,
        );
        for i in 0..6 {
            let a = (i as f32) * std::f32::consts::PI / 3.0;
            rt.DrawLine(
                D2D_POINT_2F {
                    x: cx + a.cos() * 4.2,
                    y: cy + a.sin() * 4.2,
                },
                D2D_POINT_2F {
                    x: cx + a.cos() * 6.5,
                    y: cy + a.sin() * 6.5,
                },
                brush,
                1.4,
                stroke,
            );
        }
    }
}

fn extract_highlight_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|t| !t.starts_with('!') && *t != "|" && !t.contains(':'))
        .flat_map(|t| {
            t.trim_matches('"')
                .trim_start_matches('~')
                .split(['*', '?'])
        })
        .map(fold_unicode_lower)
        .filter(|t| !t.is_empty())
        .collect()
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

#[inline]
const fn zero_d2d_rect() -> D2D_RECT_F {
    D2D_RECT_F {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    }
}

#[inline]
fn pt_in_d2d(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn main() {
    cleanup_old_binary();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let class_name = wide_null("FlintMainWindowV2");
    let wc = WNDCLASSW {
        style: windows::Win32::UI::WindowsAndMessaging::CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            w!("FLINT"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            720,
            440,
            None,
            None,
            hinst,
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        unsafe { CoUninitialize() };
        return;
    };

    let Some(mut state) = AppState::new(hwnd, default_index_path()) else {
        unsafe { CoUninitialize() };
        return;
    };
    apply_windows11_mica(hwnd, state.theme.is_dark);

    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(state.icon_big.0 as isize),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            WPARAM(ICON_SMALL as usize),
            LPARAM(state.icon_small.0 as isize),
        );
    }

    let edit_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            44,
            14,
            500,
            26,
            hwnd,
            HMENU(EDIT_ID as _),
            hinst,
            None,
        )
        .unwrap_or_default()
    };
    state.edit_hwnd = edit_hwnd;
    let cue = wide_null("Search files...");
    unsafe {
        SendMessageW(
            edit_hwnd,
            WM_SETFONT,
            WPARAM(state.edit_font.0 as usize),
            LPARAM(1),
        );
        SendMessageW(
            edit_hwnd,
            EM_SETCUEBANNER,
            WPARAM(1),
            LPARAM(cue.as_ptr() as isize),
        );
        state.orig_edit_proc = SetWindowLongPtrW(
            edit_hwnd,
            GWLP_WNDPROC,
            edit_subclass_proc as *const () as isize,
        );
    }

    let tray_icon = state.icon_small;
    let (hk_mods, hk_vk) = state.cfg.hotkey.to_win32();
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = RegisterHotKey(
            hwnd,
            HOTKEY_ID,
            windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(hk_mods) | MOD_NOREPEAT,
            hk_vk,
        );
        add_tray_icon(hwnd, WM_TRAY, tray_icon);

        let st = &mut *state_ptr;
        if let Some(pos) = std::env::args().position(|a| a == "--query")
            && let Some(q) = std::env::args().nth(pos + 1)
        {
            st.query = q.clone();
            let qw = wide_null(&q);
            let _ = SetWindowTextW(st.edit_hwnd, PCWSTR(qw.as_ptr()));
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

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CoUninitialize();
    }
}

unsafe extern "system" fn rename_subclass_proc(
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
        match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wparam.0 as u16) {
            VK_RETURN => {
                st.commit_rename();
                return LRESULT(0);
            }
            VK_ESCAPE => {
                st.cancel_rename();
                return LRESULT(0);
            }
            _ => {}
        }
    }
    let orig: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
        unsafe { std::mem::transmute(st.orig_rename_proc) };
    unsafe { orig(hwnd, msg, wparam, lparam) }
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
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        match wparam.0 as u16 {
            k if k == VK_DOWN.0 => {
                st.move_selection(1, shift);
                return LRESULT(0);
            }
            k if k == VK_UP.0 => {
                st.move_selection(-1, shift);
                return LRESULT(0);
            }
            k if k == VK_NEXT.0 => {
                let page = st.visible_rows().max(1) as isize;
                st.move_selection(page, shift);
                return LRESULT(0);
            }
            k if k == VK_PRIOR.0 => {
                let page = st.visible_rows().max(1) as isize;
                st.move_selection(-page, shift);
                return LRESULT(0);
            }
            k if k == VK_RETURN.0 => {
                st.execute_selected(ctrl);
                return LRESULT(0);
            }
            k if k == VK_TAB.0 || k == VK_F11.0 => {
                st.toggle_mode();
                return LRESULT(0);
            }
            k if k == VK_F2.0 => {
                st.begin_rename();
                return LRESULT(0);
            }
            k if k == VK_DELETE.0 => {
                // Only send to Recycle Bin when search box has no active text selection
                let mut s0: u32 = 0;
                let mut s1: u32 = 0;
                unsafe {
                    SendMessageW(
                        hwnd,
                        0x00B0,
                        WPARAM((&mut s0 as *mut u32) as usize),
                        LPARAM((&mut s1 as *mut u32) as isize),
                    );
                }
                if s0 == s1 && st.query.is_empty() {
                    st.delete_selected();
                    return LRESULT(0);
                }
            }
            k if k == VK_ESCAPE.0 => {
                if st.rename_hwnd.is_some() {
                    st.cancel_rename();
                } else if !st.query.is_empty() {
                    st.clear_query();
                } else {
                    st.hide_and_trim_ram();
                }
                return LRESULT(0);
            }
            b if ctrl && b == b'P' as u16 => {
                st.toggle_preview();
                return LRESULT(0);
            }
            b if ctrl && b == b'D' as u16 => {
                let added = st.cfg.toggle_bookmark(&st.query);
                st.cfg.save();
                st.status_notice = Some(if added {
                    "Bookmark saved".to_owned()
                } else {
                    "Bookmark removed".to_owned()
                });
                st.invalidate();
                return LRESULT(0);
            }
            b if ctrl && b == b'R' as u16 => {
                st.start_background_reindex();
                return LRESULT(0);
            }
            b if ctrl && b == b'S' as u16 => {
                st.export_results();
                return LRESULT(0);
            }
            b if ctrl && b == 0xBC /* VK_OEM_COMMA */ => {
                show_settings_menu(st);
                return LRESULT(0);
            }
            b if ctrl && b == b'C' as u16 => {
                let mut s0: u32 = 0;
                let mut s1: u32 = 0;
                unsafe {
                    SendMessageW(
                        hwnd,
                        0x00B0,
                        WPARAM((&mut s0 as *mut u32) as usize),
                        LPARAM((&mut s1 as *mut u32) as isize),
                    );
                }
                if s0 == s1 {
                    st.copy_selected_paths(false, false);
                    return LRESULT(0);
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
        WM_CREATE | WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            if let Some(ref rt) = st.rt {
                let w = (lparam.0 & 0xFFFF) as u32;
                let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
                unsafe {
                    let _ = rt.Resize(&D2D_SIZE_U {
                        width: w.max(1),
                        height: h.max(1),
                    });
                }
            }
            st.layout_edit();
            st.invalidate();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if st.cfg.theme == ThemePref::System {
                st.theme = Theme::resolve(ThemePref::System);
                apply_windows11_mica(hwnd, st.theme.is_dark);
                st.rebuild_edit_gdi();
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            st.dpi = (wparam.0 & 0xFFFF) as u32;
            if let Some(ref rt) = st.rt {
                unsafe { rt.SetDpi(st.dpi as f32, st.dpi as f32) };
            }
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                unsafe {
                    let r = *suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            st.rebuild_edit_gdi();
            st.layout_edit();
            st.invalidate();
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as _);
            unsafe {
                SetTextColor(hdc, COLORREF(st.theme.edit_fg_colorref));
                SetBkColor(hdc, COLORREF(st.theme.edit_bg_colorref));
            }
            LRESULT(st.edit_brush.0 as isize)
        }
        WM_SETCURSOR => {
            if st.mode == ViewMode::Table {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                }
                let x = pt.x as f32 / st.scale();
                let y = pt.y as f32 / st.scale();
                let on_split = y >= st.header_height()
                    && y <= st.list_top()
                    && ((x - st.col_splits[0]).abs() <= 5.0 || (x - st.col_splits[1]).abs() <= 5.0);
                if on_split || matches!(st.drag, DragState::ColResize { .. }) {
                    unsafe {
                        if let Ok(cur) = LoadCursorW(None, IDC_SIZEWE) {
                            SetCursor(cur);
                        }
                    }
                    return LRESULT(1);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if id == EDIT_ID && code == EN_CHANGE {
                let new_q = read_edit_text(st.edit_hwnd);
                if new_q != st.query {
                    st.query = new_q;
                    st.layout_edit();
                    st.run_search();
                }
                return LRESULT(0);
            }
            handle_menu_command(st, id);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_ID {
                if st.visible {
                    st.hide_and_trim_ram();
                } else {
                    st.show_and_focus();
                }
            }
            LRESULT(0)
        }
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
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
            LRESULT(0)
        }
        WM_INDEX_READY => {
            st.finish_background_reindex();
            LRESULT(0)
        }
        WM_UPDATE_READY => {
            st.finish_update_job();
            LRESULT(0)
        }
        WM_USN_DELTA => {
            st.apply_pending_usn_events();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let step = if delta > 0 { -3 } else { 3 };
            let max_scroll = st.hits.len().saturating_sub(st.visible_rows());
            st.scroll = (st.scroll as isize + step).clamp(0, max_scroll as isize) as usize;
            st.populate_visible_sizes();
            st.invalidate();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale();
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();

            match st.drag {
                DragState::Scrollbar { grab_offset_y } => {
                    let vis = st.visible_rows().max(1);
                    let max_scroll = st.hits.len().saturating_sub(vis);
                    let track_h =
                        (st.scroll_track_rect.bottom - st.scroll_track_rect.top - 8.0).max(1.0);
                    let thumb_h = st.scroll_thumb_rect.bottom - st.scroll_thumb_rect.top;
                    let travel = (track_h - thumb_h).max(1.0);
                    let rel = (y - grab_offset_y - st.scroll_track_rect.top - 4.0) / travel;
                    st.scroll = (rel.clamp(0.0, 1.0) * max_scroll as f32).round() as usize;
                    st.populate_visible_sizes();
                    st.invalidate();
                    return LRESULT(0);
                }
                DragState::ColResize { split_index } => {
                    let (w, _) = st.client_dip();
                    let list_right = w - st.preview_width(w) - 12.0;
                    let date_w = 138.0;
                    let size_w = 88.0;
                    let usable = (list_right - 16.0 - date_w - size_w).max(160.0);
                    if split_index == 0 {
                        let ratio = ((x - 12.0) / usable).clamp(0.15, 0.65);
                        st.cfg.name_col_ratio = ratio;
                    }
                    st.invalidate();
                    return LRESULT(0);
                }
                DragState::None => {}
            }

            let new_btn = st
                .btn_rects
                .iter()
                .find(|(r, _)| pt_in_d2d(x, y, *r))
                .map(|(_, k)| *k);
            let new_thumb = pt_in_d2d(x, y, st.scroll_thumb_rect);
            let list_top = st.list_top();
            let (_, ch) = st.client_dip();
            let (cw, _) = st.client_dip();
            let list_right = cw - st.preview_width(cw) - 12.0;
            let status_top = ch - st.status_height();
            let new_row = if y >= list_top && y < status_top && x < list_right {
                let row = ((y - list_top) / st.row_height().max(1.0)) as usize;
                let idx = st.scroll + row;
                (idx < st.hits.len()).then_some(idx)
            } else {
                None
            };
            if new_btn != st.hovered_btn
                || new_thumb != st.hover_scroll_thumb
                || new_row != st.hovered_row
            {
                st.hovered_btn = new_btn;
                st.hover_scroll_thumb = new_thumb;
                st.hovered_row = new_row;
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if matches!(st.drag, DragState::ColResize { .. }) {
                st.cfg.save();
            }
            if !matches!(st.drag, DragState::None) {
                st.drag = DragState::None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                st.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale();
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();
            st.cancel_rename();

            // 1. Header buttons
            if let Some((_, kind)) = st.btn_rects.iter().find(|(r, _)| pt_in_d2d(x, y, *r)) {
                match *kind {
                    HeaderBtn::Clear => st.clear_query(),
                    HeaderBtn::Bookmark => show_bookmarks_menu(st),
                    HeaderBtn::Preview => st.toggle_preview(),
                    HeaderBtn::Mode => st.toggle_mode(),
                    HeaderBtn::Settings => show_settings_menu(st),
                }
                return LRESULT(0);
            }

            // 2. Interactive scrollbar drag / page-jump
            if pt_in_d2d(x, y, st.scroll_thumb_rect) {
                st.drag = DragState::Scrollbar {
                    grab_offset_y: y - st.scroll_thumb_rect.top,
                };
                unsafe { SetCapture(hwnd) };
                return LRESULT(0);
            }
            if pt_in_d2d(x, y, st.scroll_track_rect) {
                let page = st.visible_rows().max(1) as isize;
                let dir = if y < st.scroll_thumb_rect.top {
                    -page
                } else {
                    page
                };
                let max_scroll = st.hits.len().saturating_sub(st.visible_rows());
                st.scroll = (st.scroll as isize + dir).clamp(0, max_scroll as isize) as usize;
                st.populate_visible_sizes();
                st.invalidate();
                return LRESULT(0);
            }

            // 3. Underlined filter tabs (Table mode)
            for &(tr, preset) in &st.tab_rects {
                if pt_in_d2d(x, y, tr) {
                    st.preset = preset;
                    st.run_search();
                    return LRESULT(0);
                }
            }

            // 4. Table column resize handles & sort click
            if st.mode == ViewMode::Table && y >= st.header_height() && y <= st.list_top() {
                if (x - st.col_splits[0]).abs() <= 5.0 {
                    st.drag = DragState::ColResize { split_index: 0 };
                    unsafe { SetCapture(hwnd) };
                    return LRESULT(0);
                }
                for &(crc, field) in &st.col_rects {
                    if pt_in_d2d(x, y, crc) {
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
                        st.run_search_preserve_view();
                        return LRESULT(0);
                    }
                }
            }

            // 5. Row selection with Ctrl/Shift multi-select
            let list_top = st.list_top();
            let (cw, ch) = st.client_dip();
            let list_right = cw - st.preview_width(cw) - 12.0;
            if y >= list_top && y < ch - st.status_height() && x < list_right {
                let row = ((y - list_top) / st.row_height().max(1.0)) as usize;
                let idx = st.scroll + row;
                if idx < st.hits.len() {
                    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                    if shift {
                        let lo = st.anchor.min(idx);
                        let hi = st.anchor.max(idx);
                        st.multi_sel.clear();
                        for i in lo..=hi {
                            st.multi_sel.insert(i);
                        }
                    } else if ctrl {
                        if st.multi_sel.is_empty() {
                            st.multi_sel.insert(st.selected);
                        }
                        if !st.multi_sel.insert(idx) {
                            st.multi_sel.remove(&idx);
                        }
                        st.anchor = idx;
                    } else {
                        st.multi_sel.clear();
                        st.anchor = idx;
                    }
                    st.selected = idx;
                    st.sync_preview();
                    st.invalidate();
                }
            }
            unsafe {
                let _ = SetFocus(st.edit_hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();
            if y >= st.list_top() {
                st.execute_selected(false);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();
            let list_top = st.list_top();
            if y >= list_top {
                let row = ((y - list_top) / st.row_height().max(1.0)) as usize;
                let idx = st.scroll + row;
                if idx < st.hits.len() {
                    if !st.multi_sel.contains(&idx) {
                        st.multi_sel.clear();
                        st.selected = idx;
                        st.anchor = idx;
                    }
                    st.sync_preview();
                    st.invalidate();
                    show_row_context_menu(hwnd, st.selected_indices().len());
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
            }
            st.paint();
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            st.hide_and_trim_ram();
            LRESULT(0)
        }
        WM_DESTROY => {
            st.usn_stop.store(true, Ordering::SeqCst);
            st.discard_render_target();
            unsafe {
                let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
                remove_tray_icon(hwnd);
                if !st.icon_big.is_invalid() {
                    let _ = DestroyIcon(st.icon_big);
                }
                if !st.icon_small.is_invalid() {
                    let _ = DestroyIcon(st.icon_small);
                }
                if !st.edit_font.is_invalid() {
                    let _ = DeleteObject(st.edit_font);
                }
                if !st.edit_brush.is_invalid() {
                    let _ = DeleteObject(st.edit_brush);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn handle_menu_command(st: &mut AppState, id: usize) {
    match id {
        MENU_OPEN => st.show_and_focus(),
        MENU_TOGGLE_MODE => {
            st.show_and_focus();
            st.toggle_mode();
        }
        MENU_REINDEX | SET_REINDEX => {
            st.show_and_focus();
            st.start_background_reindex();
        }
        MENU_CHECK_UPDATE | SET_CHECK_UPDATE => {
            st.show_and_focus();
            st.start_update_check();
        }
        MENU_INSTALL_UPDATE | SET_INSTALL_UPDATE => {
            st.show_and_focus();
            st.start_update_install();
        }
        MENU_EXIT => unsafe {
            let _ = DestroyWindow(st.hwnd);
        },
        CTX_OPEN => st.execute_selected(false),
        CTX_REVEAL => st.execute_selected(true),
        CTX_TERMINAL => {
            if let Some(hit) = st.hits.get(st.selected) {
                open_in_terminal(st.hwnd, &hit.full_path, hit.is_dir);
            }
        }
        CTX_RENAME => st.begin_rename(),
        CTX_DELETE => st.delete_selected(),
        CTX_COPY_PATH => st.copy_selected_paths(false, false),
        CTX_COPY_NAME => st.copy_selected_paths(true, false),
        CTX_COPY_PARENT => st.copy_selected_paths(false, true),
        CTX_EXPORT | SET_EXPORT => st.export_results(),
        SET_THEME_SYS => st.apply_theme_pref(ThemePref::System),
        SET_THEME_DARK => st.apply_theme_pref(ThemePref::Dark),
        SET_THEME_LIGHT => st.apply_theme_pref(ThemePref::Light),
        id if (SET_HK_BASE..SET_HK_BASE + HotkeyPreset::ALL.len()).contains(&id) => {
            st.apply_hotkey(HotkeyPreset::ALL[id - SET_HK_BASE]);
        }
        SET_SVC_TOGGLE => {
            if flint_ntfs::ping_service() {
                match flint_ntfs::service::uninstall_service() {
                    Ok(()) => st.status_notice = Some("Service removed".to_owned()),
                    Err(e) => st.status_notice = Some(format!("Service error: {e}")),
                }
            } else if let Ok(cur) = std::env::current_exe() {
                let svc_exe = cur.parent().unwrap_or(Path::new(".")).join("flint-svc.exe");
                match flint_ntfs::service::install_and_start_service(&svc_exe) {
                    Ok(()) => st.status_notice = Some("NTFS service started".to_owned()),
                    Err(e) => st.status_notice = Some(format!("Run as Admin: {e}")),
                }
            }
            st.invalidate();
        }
        SET_ABOUT => {
            let mem = current_process_memory();
            let count = st.index.as_ref().map(|i| i.entry_count()).unwrap_or(0);
            st.status_notice = Some(format!(
                "FLINT v{VERSION} | {} items | {:.1} MB private RAM",
                format_count(count),
                mem.private_bytes as f64 / (1024.0 * 1024.0)
            ));
            st.invalidate();
        }
        BM_TOGGLE_CURRENT => {
            let added = st.cfg.toggle_bookmark(&st.query);
            st.cfg.save();
            st.status_notice = Some(if added {
                "Bookmark saved".to_owned()
            } else {
                "Bookmark removed".to_owned()
            });
            st.invalidate();
        }
        id if (BM_ITEM_BASE..BM_ITEM_BASE + 32).contains(&id) => {
            if let Some(q) = st.cfg.bookmarks.get(id - BM_ITEM_BASE).cloned() {
                st.set_query_text(&q);
            }
        }
        id if (REC_ITEM_BASE..REC_ITEM_BASE + 32).contains(&id) => {
            if let Some(q) = st.cfg.recent_queries.get(id - REC_ITEM_BASE).cloned() {
                st.set_query_text(&q);
            }
        }
        _ => {}
    }
}

fn show_row_context_menu(hwnd: HWND, sel_count: usize) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let del_label = if sel_count > 1 {
            format!("Move {sel_count} Items to Recycle Bin\tDel")
        } else {
            "Move to Recycle Bin\tDel".to_owned()
        };
        append_item(menu, CTX_OPEN, "Open\tEnter", false);
        append_item(menu, CTX_REVEAL, "Reveal in Explorer\tCtrl+Enter", false);
        append_item(menu, CTX_TERMINAL, "Open in Terminal", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, CTX_RENAME, "Rename\tF2", false);
        append_item(menu, CTX_DELETE, &del_label, false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, CTX_COPY_PATH, "Copy Full Path\tCtrl+C", false);
        append_item(menu, CTX_COPY_NAME, "Copy Filename", false);
        append_item(menu, CTX_COPY_PARENT, "Copy Parent Folder", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, CTX_EXPORT, "Export Results...\tCtrl+S", false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN, pt.x, pt.y, 0, hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

fn show_bookmarks_menu(st: &AppState) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        if !st.query.trim().is_empty() {
            let lbl = if st.cfg.is_bookmarked(&st.query) {
                "Remove Bookmark\tCtrl+D"
            } else {
                "Bookmark Current Query\tCtrl+D"
            };
            append_item(menu, BM_TOGGLE_CURRENT, lbl, false);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        if !st.cfg.bookmarks.is_empty() {
            for (i, b) in st.cfg.bookmarks.iter().enumerate() {
                append_item(menu, BM_ITEM_BASE + i, b, false);
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        for (i, r) in st.cfg.recent_queries.iter().take(8).enumerate() {
            append_item(menu, REC_ITEM_BASE + i, r, false);
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(st.hwnd);
        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN, pt.x, pt.y, 0, st.hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

fn show_settings_menu(st: &AppState) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        append_item(
            menu,
            SET_THEME_SYS,
            "Theme: System",
            st.cfg.theme == ThemePref::System,
        );
        append_item(
            menu,
            SET_THEME_DARK,
            "Theme: Dark",
            st.cfg.theme == ThemePref::Dark,
        );
        append_item(
            menu,
            SET_THEME_LIGHT,
            "Theme: Light",
            st.cfg.theme == ThemePref::Light,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (i, hk) in HotkeyPreset::ALL.iter().enumerate() {
            append_item(
                menu,
                SET_HK_BASE + i,
                &format!("Shortcut: {}", hk.label()),
                st.cfg.hotkey == *hk,
            );
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, SET_REINDEX, "Rebuild Index\tCtrl+R", false);
        append_item(menu, SET_EXPORT, "Export Results...\tCtrl+S", false);
        let svc_running = flint_ntfs::ping_service();
        append_item(
            menu,
            SET_SVC_TOGGLE,
            if svc_running {
                "Stop & Remove NTFS Service"
            } else {
                "Install NTFS Service (Admin)"
            },
            svc_running,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if let Some(ref rel) = st.available_release {
            append_item(
                menu,
                SET_INSTALL_UPDATE,
                &format!("Install Update {}", rel.tag_name),
                false,
            );
        } else {
            append_item(menu, SET_CHECK_UPDATE, "Check for Updates", false);
        }
        append_item(menu, SET_ABOUT, &format!("About FLINT v{VERSION}"), false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(st.hwnd);
        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN, pt.x, pt.y, 0, st.hwnd, None);
        let _ = DestroyMenu(menu);
    }
}

fn show_tray_menu(hwnd: HWND, pending_tag: Option<&str>) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        append_item(menu, MENU_OPEN, "Open FLINT", false);
        append_item(menu, MENU_TOGGLE_MODE, "Switch Compact / Table", false);
        append_item(menu, MENU_REINDEX, "Rebuild Index", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if let Some(tag) = pending_tag {
            append_item(
                menu,
                MENU_INSTALL_UPDATE,
                &format!("Install Update {tag}"),
                false,
            );
        } else {
            append_item(menu, MENU_CHECK_UPDATE, "Check for Updates", false);
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        append_item(menu, MENU_EXIT, "Exit", false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

unsafe fn append_item(menu: HMENU, id: usize, label: &str, checked: bool) {
    let w = wide_null(label);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
    }
}

fn read_edit_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_terms_skip_modifiers_and_utf16_ranges_match() {
        let t = extract_highlight_terms("ext:rs !node_modules \"Cargo.toml\" ~flint | main");
        assert_eq!(t, vec!["cargo.toml", "flint", "main"]);

        let ranges =
            find_utf16_match_ranges("İstanbul_flint.rs", &["istanbul".into(), "flint".into()]);
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0], (0, 8));
        assert_eq!(ranges[1], (9, 5));

        // Partial fuzzy mismatch must not highlight stray prefix characters.
        assert!(find_utf16_match_ranges("Cargo.toml", &["czq".into()]).is_empty());

        // Wildcard patterns split into clean highlight tokens.
        assert_eq!(
            extract_highlight_terms("cargo*.toml"),
            vec!["cargo", ".toml"]
        );
    }
}
