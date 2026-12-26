//! Direct2D / DirectWrite text helpers, exact UTF-16 match highlighting, and 1.3px vector icons.

use flint_core::format::fold_unicode_lower;
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_ROUNDED_RECT, ID2D1HwndRenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::core::PCWSTR;

use crate::actions::wide_null;

pub fn make_text_format(
    dw: &IDWriteFactory,
    face: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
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
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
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

pub unsafe fn fill_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    color: D2D1_COLOR_F,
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

pub unsafe fn fill_round_rect(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    rect: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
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

pub unsafe fn draw_text_fmt(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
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
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

/// Renders a single ellipsized `IDWriteTextLayout` with crisp translucent highlight pills
/// drawn underneath matched characters (exact UTF-16 hit-testing, zero double-ellipsis).
#[allow(clippy::too_many_arguments)]
pub unsafe fn draw_highlighted_layout(
    rt: &ID2D1HwndRenderTarget,
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
    text: &str,
    terms: &[String],
    rect: D2D_RECT_F,
    base_color: D2D1_COLOR_F,
    match_text: D2D1_COLOR_F,
    match_bg: D2D1_COLOR_F,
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
                    DWRITE_TEXT_RANGE {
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

/// Maps contiguous (or complete fuzzy subsequence) matches to `(utf16_start, utf16_len)` ranges.
pub fn find_utf16_match_ranges(text: &str, terms: &[String]) -> Vec<(u32, u32)> {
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

pub fn extract_highlight_terms(query: &str) -> Vec<String> {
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

pub unsafe fn draw_search_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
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

pub unsafe fn draw_close_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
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

pub unsafe fn draw_preview_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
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

pub unsafe fn draw_mode_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    is_table: bool,
    color: D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        if is_table {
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

pub unsafe fn draw_star_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    filled: bool,
    color: D2D1_COLOR_F,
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
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: 2.2,
                    radiusY: 2.2,
                },
                brush,
            );
        }
    }
}

pub unsafe fn draw_settings_icon(
    rt: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    cx: f32,
    cy: f32,
    color: D2D1_COLOR_F,
    stroke: Option<&ID2D1StrokeStyle>,
) {
    unsafe {
        brush.SetColor(&color);
        rt.DrawEllipse(
            &D2D1_ELLIPSE {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlight_terms_skip_modifiers_wildcards_and_partial_fuzzy() {
        let t = extract_highlight_terms("ext:rs !node_modules \"Cargo.toml\" ~flint | main");
        assert_eq!(t, vec!["cargo.toml", "flint", "main"]);

        let ranges =
            find_utf16_match_ranges("İstanbul_flint.rs", &["istanbul".into(), "flint".into()]);
        assert_eq!(ranges, vec![(0, 8), (9, 5)]);

        assert!(find_utf16_match_ranges("Cargo.toml", &["czq".into()]).is_empty());
        assert_eq!(
            extract_highlight_terms("cargo*.toml"),
            vec!["cargo", ".toml"]
        );
    }
}
