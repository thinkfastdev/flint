//! Lazy cache of real Windows shell file/folder icons converted to Direct2D bitmaps.
//! Uses `SHGFI_USEFILEATTRIBUTES` so listing thousands of results never touches disk.

use std::collections::HashMap;
use std::mem::size_of;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_PROPERTIES, ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::PCWSTR;

const MAX_CACHED_ICONS: usize = 256;

#[derive(Default)]
pub struct IconCache {
    map: HashMap<String, Option<ID2D1Bitmap>>,
}

impl IconCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::with_capacity(64),
        }
    }

    /// Drops cached device-dependent bitmaps (called on D2D target recreation).
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Returns a crisp Windows shell icon for `name` (or folder if `is_dir`).
    pub fn get_or_load(
        &mut self,
        rt: &ID2D1RenderTarget,
        name: &str,
        is_dir: bool,
    ) -> Option<ID2D1Bitmap> {
        let key = if is_dir {
            "<DIR>".to_owned()
        } else {
            match name.rfind('.') {
                Some(dot) if dot + 1 < name.len() && name.len() - dot <= 16 => {
                    name[dot..].to_ascii_lowercase()
                }
                _ => "<FILE>".to_owned(),
            }
        };

        if let Some(entry) = self.map.get(&key) {
            return entry.clone();
        }
        if self.map.len() >= MAX_CACHED_ICONS {
            self.map.clear();
        }

        let bitmap =
            fetch_shell_icon(if is_dir { "folder" } else { &key }, is_dir).and_then(|hicon| {
                let bmp = hicon_to_d2d_bitmap(rt, hicon);
                unsafe {
                    let _ = DestroyIcon(hicon);
                }
                bmp
            });

        self.map.insert(key, bitmap.clone());
        bitmap
    }
}

fn fetch_shell_icon(pseudo_name: &str, is_dir: bool) -> Option<HICON> {
    let mut wide: Vec<u16> = pseudo_name.encode_utf16().collect();
    wide.push(0);
    let mut sfi = SHFILEINFOW::default();
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let flags = SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES;
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            attrs,
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if res != 0 && !sfi.hIcon.is_invalid() {
        Some(sfi.hIcon)
    } else {
        None
    }
}

fn hicon_to_d2d_bitmap(rt: &ID2D1RenderTarget, hicon: HICON) -> Option<ID2D1Bitmap> {
    let mut ii = ICONINFO::default();
    unsafe { GetIconInfo(hicon, &mut ii) }.ok()?;
    let hbm_color = ii.hbmColor;
    let hbm_mask = ii.hbmMask;

    let result = (|| {
        if hbm_color.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                hbm_color,
                size_of::<BITMAP>() as i32,
                Some((&mut bm as *mut BITMAP).cast()),
            )
        };
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let w = bm.bmWidth as u32;
        let h = bm.bmHeight as u32;
        let mut pixels = vec![0u8; (w * h * 4) as usize];

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let hdc = unsafe { CreateCompatibleDC(None) };
        let scanlines = unsafe {
            GetDIBits(
                hdc,
                hbm_color,
                0,
                h,
                Some(pixels.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        unsafe {
            let _ = DeleteDC(hdc);
        }
        if scanlines == 0 {
            return None;
        }

        // Ensure premultiplied BGRA (handle legacy icons whose alpha channel is all zero).
        let any_alpha = pixels.chunks_exact(4).any(|p| p[3] != 0);
        if any_alpha {
            for p in pixels.chunks_exact_mut(4) {
                let a = p[3] as u16;
                p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
                p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
                p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
            }
        } else {
            for p in pixels.chunks_exact_mut(4) {
                p[3] = 255;
            }
        }

        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            rt.CreateBitmap(
                windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(pixels.as_ptr().cast()),
                w * 4,
                &props,
            )
            .ok()
        }
    })();

    unsafe {
        if !hbm_color.is_invalid() {
            let _ = DeleteObject(hbm_color);
        }
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_mask);
        }
    }
    result
}
