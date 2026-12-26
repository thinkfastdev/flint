//! Safe, zero-COM-handler local preview loader (text, code, images via WIC, metadata).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{Interface, PCWSTR};

use crate::theme::{format_bytes, format_local_date};

const MAX_TEXT_PREVIEW_BYTES: usize = 24 * 1024;
const MAX_IMAGE_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_PREVIEW_DIM: u32 = 1280;

pub enum PreviewContent {
    Empty,
    Text {
        header: String,
        body: String,
        truncated: bool,
    },
    Image {
        header: String,
        width: u32,
        height: u32,
        bitmap: ID2D1Bitmap,
    },
    Info {
        header: String,
        lines: Vec<(String, String)>,
    },
}

pub fn load_preview(rt: &ID2D1RenderTarget, path: &str, is_dir: bool) -> PreviewContent {
    let p = Path::new(path);
    let meta = std::fs::metadata(p).ok();
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_owned();

    if is_dir {
        let mut child_count = 0usize;
        if let Ok(rd) = std::fs::read_dir(p) {
            for _ in rd.take(501).flatten() {
                child_count += 1;
            }
        }
        let count_str = if child_count > 500 {
            "500+ items".to_owned()
        } else {
            format!("{child_count} items")
        };
        let modified = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format_local_date(d.as_secs() as i64))
            .unwrap_or_else(|| "—".to_owned());

        return PreviewContent::Info {
            header: name,
            lines: vec![
                ("Type".to_owned(), "Folder".to_owned()),
                ("Contents".to_owned(), count_str),
                ("Modified".to_owned(), modified),
                ("Path".to_owned(), path.to_owned()),
            ],
        };
    }

    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| format_local_date(d.as_secs() as i64))
        .unwrap_or_else(|| "—".to_owned());
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // 1. Try image preview via Windows Imaging Component (WIC)
    if matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "tif" | "tiff"
    ) && size <= MAX_IMAGE_FILE_BYTES
        && let Some((w, h, bitmap)) = load_wic_bitmap(rt, path)
    {
        return PreviewContent::Image {
            header: name,
            width: w,
            height: h,
            bitmap,
        };
    }

    // 2. Try text preview (binary NUL-byte safe)
    if size > 0
        && size <= 8 * 1024 * 1024
        && let Ok(f) = File::open(p)
    {
        let cap = MAX_TEXT_PREVIEW_BYTES.min(size as usize);
        let mut buf = Vec::with_capacity(cap);
        if f.take(cap as u64).read_to_end(&mut buf).is_ok() {
            let n = buf.len();
            let sample = &buf[..n.min(2048)];
            let looks_binary = sample.contains(&0);
            if !looks_binary {
                let raw_text = String::from_utf8_lossy(&buf);
                let mut numbered = String::with_capacity(raw_text.len() + 256);
                for (i, line) in raw_text.lines().take(120).enumerate() {
                    if i > 0 {
                        numbered.push('\n');
                    }
                    let clipped: String = line.chars().take(160).collect();
                    numbered.push_str(&format!("{:>3}  {}", i + 1, clipped));
                }
                return PreviewContent::Text {
                    header: format!("{name}  ({})", format_bytes(size)),
                    body: numbered,
                    truncated: size as usize > MAX_TEXT_PREVIEW_BYTES
                        || raw_text.lines().count() > 120,
                };
            }
        }
    }

    // 3. Fallback metadata summary
    PreviewContent::Info {
        header: name,
        lines: vec![
            (
                "Type".to_owned(),
                if ext.is_empty() {
                    "File".to_owned()
                } else {
                    format!("{} file", ext.to_uppercase())
                },
            ),
            ("Size".to_owned(), format_bytes(size)),
            ("Modified".to_owned(), modified),
            ("Path".to_owned(), path.to_owned()),
        ],
    }
}

fn load_wic_bitmap(rt: &ID2D1RenderTarget, path: &str) -> Option<(u32, u32, ID2D1Bitmap)> {
    let factory: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let mut wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let decoder = unsafe {
        factory.CreateDecoderFromFilename(
            PCWSTR(wide.as_mut_ptr()),
            None,
            windows::Win32::Foundation::GENERIC_READ,
            WICDecodeMetadataCacheOnLoad,
        )
    }
    .ok()?;
    let frame = unsafe { decoder.GetFrame(0) }.ok()?;
    let mut w = 0u32;
    let mut h = 0u32;
    unsafe { frame.GetSize(&mut w, &mut h) }.ok()?;
    if w == 0 || h == 0 {
        return None;
    }

    // Cap decoded bitmap dimensions so a small compressed giant image cannot spike RAM.
    let source: IWICBitmapSource = if w > MAX_PREVIEW_DIM || h > MAX_PREVIEW_DIM {
        let scale = (MAX_PREVIEW_DIM as f64 / w.max(h) as f64).min(1.0);
        let sw = ((w as f64 * scale).round() as u32).max(1);
        let sh = ((h as f64 * scale).round() as u32).max(1);
        let scaler = unsafe { factory.CreateBitmapScaler() }.ok()?;
        unsafe { scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeFant) }.ok()?;
        scaler.cast().ok()?
    } else {
        frame.cast().ok()?
    };

    let converter = unsafe { factory.CreateFormatConverter() }.ok()?;
    unsafe {
        converter.Initialize(
            &source,
            &GUID_WICPixelFormat32bppPBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
    }
    .ok()?;

    let bitmap = unsafe { rt.CreateBitmapFromWicBitmap(&converter, None) }.ok()?;
    Some((w, h, bitmap))
}
