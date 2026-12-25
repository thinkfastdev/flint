//! Native Windows shell actions: open file, reveal in Explorer, clipboard copy,
//! Windows 11 DWM rounded dark chrome, procedural FLINT Ember icon, and system tray lifecycle.

use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, HICON, ICONINFO, IDI_APPLICATION, LoadIconW, SW_SHOWNORMAL,
};

const CF_UNICODETEXT: u32 = 13;
pub const TRAY_ICON_ID: u32 = 1;

pub fn wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Programmatically renders a crisp geometric FLINT icon (graphite chamfered badge + Ember
/// spark diamond) at `size x size` pixels — sharp at 16x16 tray and 32x32 titlebar with zero
/// external `.ico` files.
pub fn create_flint_icon(size: i32) -> HICON {
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = size;
    bmi.bmiHeader.biHeight = -size; // top-down DIB
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    let mut bits_ptr = null_mut();
    // SAFETY: Standard 32-bit BGRA DIB creation.
    let hbm_color = unsafe {
        CreateDIBSection(
            null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            null_mut(),
            0,
        )
    };
    if hbm_color.is_null() || bits_ptr.is_null() {
        return unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
    }

    let n = (size * size) as usize;
    // SAFETY: `bits_ptr` points to `size * size` BGRA u32 pixels owned by `hbm_color`.
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), n) };
    let half = (size as f32 - 1.0) * 0.5;
    let rad = half * 0.88;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - half) / rad;
            let dy = (y as f32 - half) / rad;
            let manhattan = dx.abs() + dy.abs();
            let cheb = dx.abs().max(dy.abs());

            // Rounded-chamfer graphite tile + crisp Ember spark diamond in the center
            let px = if manhattan <= 0.62 {
                // Flint Ember spark facet (#E07A2F -> warm bright highlight on top-left facet)
                if dx + dy < -0.05 {
                    0xFF_F2_99_4A // bright ember highlight (ARGB)
                } else {
                    0xFF_E0_7A_2F // primary Flint Ember (ARGB)
                }
            } else if cheb <= 0.96 && manhattan <= 1.48 {
                if cheb >= 0.84 || manhattan >= 1.36 {
                    0xFF_38_3B_44 // crisp slate border
                } else {
                    0xFF_18_1A_1F // deep graphite tile
                }
            } else {
                0x00_00_00_00 // transparent corner
            };
            pixels[(y * size + x) as usize] = px;
        }
    }

    // 1-bit monochrome mask (0 = opaque where alpha drives transparency)
    let hbm_mask = unsafe { CreateBitmap(size, size, 1, 1, null()) };
    let ii = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let hicon = unsafe { CreateIconIndirect(&ii) };
    unsafe {
        DeleteObject(hbm_color);
        DeleteObject(hbm_mask);
    }
    if hicon.is_null() {
        unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
    } else {
        hicon
    }
}

pub fn apply_windows11_chrome(hwnd: HWND, is_dark: bool) {
    let dark_val: i32 = i32::from(is_dark);
    let corner_val: u32 = DWMWCP_ROUND as u32;
    // SAFETY: Valid window handle and exact attribute struct sizes.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&dark_val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&corner_val as *const u32).cast(),
            size_of::<u32>() as u32,
        );
    }
}

pub fn open_path(hwnd: HWND, path: &str) {
    let verb = wide_null("open");
    let target = wide_null(path);
    // SAFETY: NUL-terminated UTF-16 pointers passed to ShellExecuteW.
    unsafe {
        ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn reveal_in_explorer(hwnd: HWND, path: &str) {
    let verb = wide_null("open");
    let exe = wide_null("explorer.exe");
    let args = wide_null(&format!("/select,\"{path}\""));
    // SAFETY: NUL-terminated UTF-16 pointers passed to ShellExecuteW.
    unsafe {
        ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            exe.as_ptr(),
            args.as_ptr(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    let wide = wide_null(text);
    let bytes = wide.len() * size_of::<u16>();
    // SAFETY: Standard Win32 clipboard ownership transfer via GlobalAlloc(GMEM_MOVEABLE).
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem).cast::<u16>();
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT, hmem);
        }
        CloseClipboard();
    }
    true
}

pub fn add_tray_icon(hwnd: HWND, callback_msg: u32, icon: HICON) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = callback_msg;
    nid.hIcon = icon;
    let tip = "FLINT — Alt+Space to search";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }
    // SAFETY: Properly initialized NOTIFYICONDATAW struct.
    unsafe {
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    // SAFETY: Removing the icon registered with `TRAY_ICON_ID`.
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}
