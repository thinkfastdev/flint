//! Native Windows 11 shell actions: Mica backdrop, DWM chrome, Recycle Bin delete,
//! Open in Terminal, Save-As export dialog, clipboard copy, procedural icon, and tray icon.

use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SHFileOperationW, Shell_NotifyIconW,
    ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, IDI_APPLICATION, LoadIconW, SW_SHOWNORMAL,
};
use windows::core::{PCWSTR, PWSTR};

const CF_UNICODETEXT: u32 = 13;
pub const TRAY_ICON_ID: u32 = 1;

pub fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Applies Windows 11 rounded corners, immersive dark titlebar, and Mica system backdrop.
pub fn apply_windows11_mica(hwnd: HWND, is_dark: bool) {
    let dark_val: i32 = i32::from(is_dark);
    let corner_val: u32 = DWMWCP_ROUND.0 as u32;
    let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_MAINWINDOW;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_val as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&backdrop as *const DWM_SYSTEMBACKDROP_TYPE).cast(),
            size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        );
    }
}

/// Quiet geometric FLINT icon (monochrome slate tile + crisp light facet) — sharp at 16x16 & 32x32.
pub fn create_flint_icon(size: i32) -> HICON {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr = std::ptr::null_mut();
    let Ok(hbm_color) =
        (unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) })
    else {
        return unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
    };
    if bits_ptr.is_null() {
        unsafe {
            let _ = DeleteObject(hbm_color);
        }
        return unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
    }

    let pixels =
        unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), (size * size) as usize) };
    let half = (size as f32 - 1.0) * 0.5;
    let rad = half * 0.90;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - half) / rad;
            let dy = (y as f32 - half) / rad;
            let manhattan = dx.abs() + dy.abs();
            let cheb = dx.abs().max(dy.abs());
            let px = if manhattan <= 0.56 {
                if dx + dy < -0.05 {
                    0xFF_F5_F5_F5 // clean top highlight facet
                } else {
                    0xFF_60_CD_FF // subtle Windows blue accent facet
                }
            } else if cheb <= 0.94 && manhattan <= 1.46 {
                if cheb >= 0.84 || manhattan >= 1.36 {
                    0xFF_44_44_4A
                } else {
                    0xFF_1E_1E_22
                }
            } else {
                0x00_00_00_00
            };
            pixels[(y * size + x) as usize] = px;
        }
    }

    let hbm_mask = unsafe { CreateBitmap(size, size, 1, 1, None) };
    let ii = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = unsafe { CreateIconIndirect(&ii) };
    unsafe {
        let _ = DeleteObject(hbm_color);
        let _ = DeleteObject(hbm_mask);
    }
    hicon.unwrap_or_else(|_| unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() })
}

pub fn open_path(hwnd: HWND, path: &str) {
    let verb = wide_null("open");
    let target = wide_null(path);
    unsafe {
        ShellExecuteW(
            hwnd,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn reveal_in_explorer(hwnd: HWND, path: &str) {
    let verb = wide_null("open");
    let exe = wide_null("explorer.exe");
    let args = wide_null(&format!("/select,\"{path}\""));
    unsafe {
        ShellExecuteW(
            hwnd,
            PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens the native Windows File Properties dialog (`Alt+Enter`).
pub fn show_properties(hwnd: HWND, path: &str) {
    let verb = wide_null("properties");
    let file = wide_null(path);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut sei);
    }
}

pub fn open_in_terminal(hwnd: HWND, path: &str, is_dir: bool) {
    let dir = if is_dir {
        path.to_owned()
    } else {
        Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_owned())
    };
    let verb = wide_null("open");
    let exe = wide_null("wt.exe");
    let args = wide_null(&format!("-d \"{dir}\""));
    let res = unsafe {
        ShellExecuteW(
            hwnd,
            PCWSTR(verb.as_ptr()),
            PCWSTR(exe.as_ptr()),
            PCWSTR(args.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Fallback to cmd.exe if Windows Terminal is not installed.
    if res.0 as isize <= 32 {
        let cmd = wide_null("cmd.exe");
        let cargs = wide_null(&format!("/K cd /d \"{dir}\""));
        unsafe {
            ShellExecuteW(
                hwnd,
                PCWSTR(verb.as_ptr()),
                PCWSTR(cmd.as_ptr()),
                PCWSTR(cargs.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

/// Sends one or more paths to the Windows Recycle Bin with native confirmation dialog.
pub fn delete_to_recycle_bin(hwnd: HWND, paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut double_null: Vec<u16> = Vec::new();
    for p in paths {
        double_null.extend(p.encode_utf16());
        double_null.push(0);
    }
    double_null.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(double_null.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: FOF_ALLOWUNDO.0 as u16,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    code == 0 && !op.fAnyOperationsAborted.as_bool()
}

/// Opens a native Save As dialog for exporting search results (`.csv` / `.txt`).
pub fn pick_export_path(hwnd: HWND) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    let default_name = "flint-results.csv";
    for (dst, src) in file_buf.iter_mut().zip(default_name.encode_utf16()) {
        *dst = src;
    }
    let filter: Vec<u16> = "CSV Files (*.csv)\0*.csv\0Text Files (*.txt)\0*.txt\0\0"
        .encode_utf16()
        .collect();
    let def_ext = wide_null("csv");

    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST,
        ..Default::default()
    };

    if unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        let end = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..end])))
    } else {
        None
    }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide = wide_null(text);
    let bytes = wide.len() * size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem).cast::<u16>();
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(hmem);
            let _ = SetClipboardData(CF_UNICODETEXT, windows::Win32::Foundation::HANDLE(hmem.0));
        } else {
            let _ = windows::Win32::Foundation::GlobalFree(hmem);
        }
        let _ = CloseClipboard();
    }
    true
}

pub fn add_tray_icon(hwnd: HWND, callback_msg: u32, icon: HICON) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: callback_msg,
        hIcon: icon,
        ..Default::default()
    };
    let tip = "FLINT";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Registers or removes `"FLINT"` under `HKCU\...\Run` so FLINT starts silently in the tray at logon.
pub fn set_start_with_windows(enabled: bool) -> bool {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::w;

    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status.is_err() {
        return false;
    }

    let ok = if enabled {
        match std::env::current_exe() {
            Ok(exe) => {
                let cmd = format!("\"{}\" --tray", exe.display());
                let wide = wide_null(&cmd);
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        wide.as_ptr().cast::<u8>(),
                        wide.len() * size_of::<u16>(),
                    )
                };
                unsafe { RegSetValueExW(hkey, w!("FLINT"), 0, REG_SZ, Some(bytes)).is_ok() }
            }
            Err(_) => false,
        }
    } else {
        // Treat missing value as success so disabling never reports an error.
        let _ = unsafe { RegDeleteValueW(hkey, w!("FLINT")) };
        true
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    ok
}
