//! Quiet Native Utility palette for Windows 11 (Direct2D + Mica).
//! Neutral chrome, system-native contrast, color reserved solely for shell icons and
//! subtle matched-substring highlighting.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::w;

#[inline]
pub const fn d2d_rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

#[inline]
pub const fn colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub is_dark: bool,
    /// Translucent backdrop fill for top search chrome (lets Windows 11 Mica breathe through).
    pub header_bg: D2D1_COLOR_F,
    /// Clean opaque content surface behind result rows and preview text.
    pub content_bg: D2D1_COLOR_F,
    pub edit_bg_colorref: u32,
    pub edit_fg_colorref: u32,
    pub surface_alt: D2D1_COLOR_F,
    pub hover_bg: D2D1_COLOR_F,
    pub selected_bg: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub match_text: D2D1_COLOR_F,
    pub match_bg: D2D1_COLOR_F,
    pub focus_accent: D2D1_COLOR_F,
    pub scroll_track: D2D1_COLOR_F,
    pub scroll_thumb: D2D1_COLOR_F,
    pub scroll_thumb_hover: D2D1_COLOR_F,
    pub preview_bg: D2D1_COLOR_F,
    pub button_hover: D2D1_COLOR_F,
    pub status_bg: D2D1_COLOR_F,
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            header_bg: d2d_rgba(0x20, 0x20, 0x20, 1.0),
            content_bg: d2d_rgba(0x19, 0x19, 0x19, 1.0),
            edit_bg_colorref: colorref(0x20, 0x20, 0x20),
            edit_fg_colorref: colorref(0xF0, 0xF0, 0xF0),
            surface_alt: d2d_rgba(0x1E, 0x1E, 0x1E, 1.0),
            hover_bg: d2d_rgba(0xFF, 0xFF, 0xFF, 0.05),
            selected_bg: d2d_rgba(0xFF, 0xFF, 0xFF, 0.09),
            divider: d2d_rgba(0xFF, 0xFF, 0xFF, 0.08),
            text_primary: d2d_rgba(0xF0, 0xF0, 0xF0, 1.0),
            text_secondary: d2d_rgba(0xB4, 0xB4, 0xB4, 1.0),
            text_muted: d2d_rgba(0x82, 0x82, 0x82, 1.0),
            match_text: d2d_rgba(0xFF, 0xFF, 0xFF, 1.0),
            match_bg: d2d_rgba(0x60, 0xCD, 0xFF, 0.22),
            focus_accent: d2d_rgba(0x60, 0xCD, 0xFF, 1.0),
            scroll_track: d2d_rgba(0xFF, 0xFF, 0xFF, 0.02),
            scroll_thumb: d2d_rgba(0xFF, 0xFF, 0xFF, 0.24),
            scroll_thumb_hover: d2d_rgba(0xFF, 0xFF, 0xFF, 0.42),
            preview_bg: d2d_rgba(0x16, 0x16, 0x16, 1.0),
            button_hover: d2d_rgba(0xFF, 0xFF, 0xFF, 0.08),
            status_bg: d2d_rgba(0x16, 0x16, 0x16, 1.0),
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            header_bg: d2d_rgba(0xF5, 0xF5, 0xF5, 1.0),
            content_bg: d2d_rgba(0xFF, 0xFF, 0xFF, 1.0),
            edit_bg_colorref: colorref(0xF5, 0xF5, 0xF5),
            edit_fg_colorref: colorref(0x1A, 0x1A, 0x1A),
            surface_alt: d2d_rgba(0xFA, 0xFA, 0xFA, 1.0),
            hover_bg: d2d_rgba(0x00, 0x00, 0x00, 0.04),
            selected_bg: d2d_rgba(0x00, 0x00, 0x00, 0.07),
            divider: d2d_rgba(0x00, 0x00, 0x00, 0.09),
            text_primary: d2d_rgba(0x1A, 0x1A, 0x1A, 1.0),
            text_secondary: d2d_rgba(0x52, 0x52, 0x52, 1.0),
            text_muted: d2d_rgba(0x76, 0x76, 0x76, 1.0),
            match_text: d2d_rgba(0x00, 0x00, 0x00, 1.0),
            match_bg: d2d_rgba(0x00, 0x67, 0xC0, 0.16),
            focus_accent: d2d_rgba(0x00, 0x5F, 0xB8, 1.0),
            scroll_track: d2d_rgba(0x00, 0x00, 0x00, 0.02),
            scroll_thumb: d2d_rgba(0x00, 0x00, 0x00, 0.24),
            scroll_thumb_hover: d2d_rgba(0x00, 0x00, 0x00, 0.42),
            preview_bg: d2d_rgba(0xFA, 0xFA, 0xFA, 1.0),
            button_hover: d2d_rgba(0x00, 0x00, 0x00, 0.06),
            status_bg: d2d_rgba(0xF5, 0xF5, 0xF5, 1.0),
        }
    }

    pub fn resolve(pref: crate::config::ThemePref) -> Self {
        match pref {
            crate::config::ThemePref::Dark => Self::dark(),
            crate::config::ThemePref::Light => Self::light(),
            crate::config::ThemePref::System => {
                if windows_uses_light_theme() {
                    Self::light()
                } else {
                    Self::dark()
                }
            }
        }
    }
}

fn windows_uses_light_theme() -> bool {
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    if status.is_ok() { data != 0 } else { false }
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

/// Formats Unix seconds in the user's local Windows timezone (`YYYY-MM-DD HH:MM`).
pub fn format_local_date(secs: i64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows::Win32::System::Time::FileTimeToSystemTime;

    if secs <= 0 {
        return "—".to_owned();
    }
    const EPOCH_DIFF_100NS: i64 = 116_444_736_000_000_000;
    let ticks = secs
        .saturating_mul(10_000_000)
        .saturating_add(EPOCH_DIFF_100NS) as u64;
    let utc_ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut local_ft = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    let ok = unsafe {
        FileTimeToLocalFileTime(&utc_ft, &mut local_ft).is_ok()
            && FileTimeToSystemTime(&local_ft, &mut st).is_ok()
    };
    if !ok {
        return "—".to_owned();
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
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_count(2_956_033), "2,956,033");
        assert_eq!(format_local_date(0), "—");
    }
}
