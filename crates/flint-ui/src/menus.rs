//! Native Win32 popup menus (context, bookmarks, settings, tray) and command dispatch.

use std::path::Path;

use flint_ntfs::memory::current_process_memory;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, DestroyWindow, GetCursorPos, HMENU, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TrackPopupMenu,
};
use windows::core::PCWSTR;

use crate::actions::{open_in_terminal, set_start_with_windows, show_properties, wide_null};
use crate::config::{HotkeyPreset, ThemePref};
use crate::theme::format_count;
use crate::{AppState, VERSION};

// Tray menu IDs
pub const MENU_OPEN: usize = 2001;
pub const MENU_TOGGLE_MODE: usize = 2002;
pub const MENU_REINDEX: usize = 2003;
pub const MENU_CHECK_UPDATE: usize = 2004;
pub const MENU_INSTALL_UPDATE: usize = 2005;
pub const MENU_EXIT: usize = 2006;

// Row context menu IDs
pub const CTX_OPEN: usize = 3001;
pub const CTX_REVEAL: usize = 3002;
pub const CTX_TERMINAL: usize = 3003;
pub const CTX_PROPERTIES: usize = 3004;
pub const CTX_RENAME: usize = 3005;
pub const CTX_DELETE: usize = 3006;
pub const CTX_COPY_PATH: usize = 3007;
pub const CTX_COPY_NAME: usize = 3008;
pub const CTX_COPY_PARENT: usize = 3009;
pub const CTX_EXPORT: usize = 3010;

// Settings menu IDs
pub const SET_THEME_SYS: usize = 4001;
pub const SET_THEME_DARK: usize = 4002;
pub const SET_THEME_LIGHT: usize = 4003;
pub const SET_HK_BASE: usize = 4010;
pub const SET_REINDEX: usize = 4020;
pub const SET_EXPORT: usize = 4021;
pub const SET_SVC_TOGGLE: usize = 4022;
pub const SET_CHECK_UPDATE: usize = 4023;
pub const SET_INSTALL_UPDATE: usize = 4024;
pub const SET_ABOUT: usize = 4025;
pub const SET_AUTOSTART: usize = 4026;

// Bookmarks / recent menu IDs
pub const BM_TOGGLE_CURRENT: usize = 5001;
pub const BM_ITEM_BASE: usize = 5100;
pub const REC_ITEM_BASE: usize = 5200;

pub fn handle_menu_command(st: &mut AppState, id: usize) {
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
        CTX_PROPERTIES => {
            if let Some(hit) = st.hits.get(st.selected) {
                show_properties(st.hwnd, &hit.full_path);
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
        SET_AUTOSTART => {
            let next = !st.cfg.start_with_windows;
            if set_start_with_windows(next) {
                st.cfg.start_with_windows = next;
                st.cfg.save();
                st.status_notice = Some(if next {
                    "Starts with Windows (tray)".to_owned()
                } else {
                    "Startup launch disabled".to_owned()
                });
            } else {
                st.status_notice = Some("Could not update startup setting".to_owned());
            }
            st.invalidate();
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

pub fn show_row_context_menu(hwnd: HWND, sel_count: usize) {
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
        append_item(menu, CTX_PROPERTIES, "Properties\tAlt+Enter", false);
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

pub fn show_bookmarks_menu(st: &AppState) {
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

pub fn show_settings_menu(st: &AppState) {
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
        append_item(
            menu,
            SET_AUTOSTART,
            "Start with Windows",
            st.cfg.start_with_windows,
        );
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

pub fn show_tray_menu(hwnd: HWND, pending_tag: Option<&str>) {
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
