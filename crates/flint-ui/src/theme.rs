//! FLINT "Graphite & Spark" design tokens — automatic Windows 11 Light/Dark theme detection,
//! DPI scaling, and local-timezone formatters. Zero AI slop, high contrast, tabular telemetry.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Time::FileTimeToSystemTime;

/// Packs RGB into Win32 `COLORREF` (`0x00BBGGRR`).
#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub is_dark: bool,
    pub bg: u32,
    pub surface: u32,
    pub surface_hover: u32,
    pub row_selected: u32,
    pub border: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub accent: u32,    // Flint Ember — matched characters & active focus
    pub accent_bg: u32, // Soft ember pill fill
    pub dir_badge: u32, // Subtle warm stone folder indicator
    pub status_bg: u32,
    pub scroll_thumb: u32,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            bg: rgb(0x11, 0x12, 0x14),
            surface: rgb(0x18, 0x1A, 0x1E),
            surface_hover: rgb(0x1F, 0x22, 0x28),
            row_selected: rgb(0x27, 0x23, 0x20),
            border: rgb(0x2A, 0x2D, 0x34),
            text_primary: rgb(0xF2, 0xF3, 0xF5),
            text_secondary: rgb(0xA1, 0xA6, 0xB3),
            text_muted: rgb(0x6E, 0x73, 0x80),
            accent: rgb(0xE0, 0x7A, 0x2F),
            accent_bg: rgb(0x33, 0x21, 0x14),
            dir_badge: rgb(0xE0, 0xA4, 0x58),
            status_bg: rgb(0x0D, 0x0E, 0x10),
            scroll_thumb: rgb(0x3B, 0x3F, 0x48),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            bg: rgb(0xF7, 0xF7, 0xF5),
            surface: rgb(0xFF, 0xFF, 0xFF),
            surface_hover: rgb(0xEF, 0xEE, 0xEA),
            row_selected: rgb(0xFB, 0xF0, 0xE6),
            border: rgb(0xE0, 0xDF, 0xDA),
            text_primary: rgb(0x18, 0x19, 0x1C),
            text_secondary: rgb(0x5A, 0x5E, 0x69),
            text_muted: rgb(0x88, 0x8C, 0x96),
            accent: rgb(0xC4, 0x5D, 0x12),
            accent_bg: rgb(0xF8, 0xE6, 0xD6),
            dir_badge: rgb(0xB8, 0x6B, 0x20),
            status_bg: rgb(0xEE, 0xED, 0xE9),
            scroll_thumb: rgb(0xC2, 0xC0, 0xB8),
        }
    }

    /// Reads Windows 10/11 `AppsUseLightTheme` so FLINT automatically matches the OS theme.
    pub fn detect_windows() -> Self {
        if windows_uses_light_theme() {
            Self::light()
        } else {
            Self::dark()
        }
    }
}

fn windows_uses_light_theme() -> bool {
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: Output pointer and size match `u32`; strings are NUL-terminated UTF-16.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    if status == 0 { data != 0 } else { false }
}

#[inline]
pub const fn dpi_scale(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes == 0 {
        "0 B".to_owned()
    } else if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Formats Unix seconds in the user's **local Windows timezone** (`YYYY-MM-DD HH:MM`)
/// using `FileTimeToLocalFileTime` + `FileTimeToSystemTime` (accurate DST & offset, zero crates).
pub fn format_local_date(secs: i64) -> String {
    if secs <= 0 {
        return "-".to_owned();
    }
    const EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
    let ticks = secs
        .saturating_mul(10_000_000)
        .saturating_add(EPOCH_DIFF_100NS) as u64;
    let utc_ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local_ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: Valid input/output FILETIME and SYSTEMTIME pointers.
    let ok = unsafe {
        FileTimeToLocalFileTime(&utc_ft, &mut local_ft) != 0
            && FileTimeToSystemTime(&local_ft, &mut st) != 0
    };
    if !ok {
        return "-".to_owned();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
    )
}

pub fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_counts_and_local_dates() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_count(3_184_728), "3,184,728");
        assert_eq!(format_local_date(0), "-");
        let d = format_local_date(1_766_700_000);
        assert_eq!(d.len(), 16);
        assert!(d.starts_with("2025-12-2"));
    }
}
