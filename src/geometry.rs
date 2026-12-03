//! Page geometry: what a page draws, in page space (PDF user units, y up),
//! for callers that need positions rather than reading-order text, such as
//! engineering drawings, whose dimensions, balloons and GD&T symbols are found
//! by where they sit and what shape they have.
//!
//! - [`TextSpan`]: decoded text with its baseline start and end, size and an
//!   approximate box. Pieces of one string or one word that the producer drew
//!   separately are joined, and a span continues across a single space, so a
//!   callout such as `12.00 ±0.05` is one span.
//! - [`PathItem`]: every stroked or filled path, segments after all transforms
//!   (page CTM, Form XObject matrices), with its paint, width, colours and dash.
//!   Clipping is not applied.
//!
//! Images are not listed here; [`crate::Document::page_images`] reports them
//! with their placement. [`Geometry::to_json`] is the shape the CLI
//! (`-geometry`) and the wasm bridge (`page_geometry`) return.

use crate::content::Seg;
use std::fmt::Write as _;

/// One page's geometry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geometry {
    /// 1-based page number.
    pub page: usize,
    /// Visible area `[x0, y0, x1, y1]` (CropBox, else MediaBox); `None` when the
    /// page declares neither.
    pub page_box: Option<[f32; 4]>,
    /// `/Rotate` in degrees clockwise (0, 90, 180 or 270), as declared.
    pub rotate: i32,
    pub texts: Vec<TextSpan>,
    pub paths: Vec<PathItem>,
    /// Image XObjects drawn, in order.
    pub images: Vec<ImageUse>,
    /// The page drew more paths than are kept (see the crate's limits).
    pub paths_truncated: bool,
}

/// A run of text on one baseline.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextSpan {
    pub text: String,
    /// Baseline start.
    pub x: f32,
    pub y: f32,
    /// Baseline end (advance-width based).
    pub end_x: f32,
    pub end_y: f32,
    /// Font size in page units.
    pub size: f32,
    /// Approximate ink box `[x0, y0, x1, y1]`: baseline to cap height, start
    /// to end, rotated with the baseline.
    pub bbox: [f32; 4],
    /// Positioned but not painted (text render mode 3 or 7), such as the
    /// OCR text layer over a scanned page.
    pub invisible: bool,
    /// Fill colour (approximate sRGB).
    pub color: [u8; 3],
    /// From the font's name or descriptor.
    pub bold: bool,
    pub italic: bool,
}

/// One `Do` of an image XObject.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImageUse {
    /// The image's object number and generation.
    pub object: (u32, u16),
    /// Image space (the unit square, row 0 at y = 1) to page space.
    pub matrix: [f32; 6],
    /// Paths painted before it (it lies above `paths[..z]`).
    pub z: usize,
    /// Where it lands on the page.
    pub bbox: [f32; 4],
}

/// A painted path.
#[derive(Debug, Clone, PartialEq)]
pub struct PathItem {
    pub segs: Vec<Seg>,
    pub stroke: bool,
    pub fill: bool,
    pub even_odd: bool,
    pub line_width: f32,
    pub stroke_rgb: [u8; 3],
    pub fill_rgb: [u8; 3],
    /// Dash pattern (on, off, …) in page units; empty for a solid line.
    pub dash: Vec<f32>,
    /// Filled with a pattern (hatching, a tiling or a shading), which
    /// `fill_rgb` does not describe.
    pub fill_pattern: bool,
    /// Box of all segment points `[x0, y0, x1, y1]` (curve control points
    /// included, so it may be slightly larger than the ink).
    pub bbox: [f32; 4],
}

impl PathItem {
    pub fn dashed(&self) -> bool {
        !self.dash.is_empty()
    }

    /// SVG path data in page space (y up, as stored).
    pub fn svg_d(&self) -> String {
        let mut d = String::new();
        for s in &self.segs {
            if !d.is_empty() {
                d.push(' ');
            }
            match *s {
                Seg::Move(x, y) => write!(d, "M{} {}", n(x), n(y)),
                Seg::Line(x, y) => write!(d, "L{} {}", n(x), n(y)),
                Seg::Curve(a, b, c, e, f, g) => {
                    write!(d, "C{} {} {} {} {} {}", n(a), n(b), n(c), n(e), n(f), n(g))
                }
                Seg::Close => write!(d, "Z"),
            }
            .ok();
        }
        d
    }
}

/// Box of a set of points; `[0; 4]` when empty.
pub(crate) fn bbox_of(pts: impl Iterator<Item = (f32, f32)>) -> [f32; 4] {
    let mut b = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for (x, y) in pts {
        if x.is_finite() && y.is_finite() {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    if b[0].is_finite() {
        b
    } else {
        [0.0; 4]
    }
}

pub(crate) fn seg_points(segs: &[Seg]) -> impl Iterator<Item = (f32, f32)> + '_ {
    segs.iter().flat_map(|s| {
        let v: [Option<(f32, f32)>; 3] = match *s {
            Seg::Move(x, y) | Seg::Line(x, y) => [Some((x, y)), None, None],
            Seg::Curve(a, b, c, d, e, f) => [Some((a, b)), Some((c, d)), Some((e, f))],
            Seg::Close => [None, None, None],
        };
        v.into_iter().flatten()
    })
}

/// A number with at most 3 decimals, no trailing zeros, never `NaN`/`inf`.
fn n(v: f32) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    let s = format!("{:.3}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() {
        "0".into()
    } else {
        s.into()
    }
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_box(out: &mut String, b: &[f32; 4]) {
    write!(out, "[{},{},{},{}]", n(b[0]), n(b[1]), n(b[2]), n(b[3])).ok();
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

impl Geometry {
    /// `{"page","box","rotate","texts":[{"text","x","y","endX","endY","size","bbox","invisible","color","bold","italic"}],
    /// "paths":[{"d","stroke","fill","evenOdd","width","strokeColor","fillColor","fillPattern","dashed","dash","bbox"}],
    /// "images":[{"bbox","z"}],"pathsTruncated"}`. Coordinates are page space, y up, at most 3 decimals.
    pub fn to_json(&self) -> String {
        let mut o = String::with_capacity(64 * (self.texts.len() + self.paths.len()) + 64);
        write!(o, "{{\"page\":{},\"box\":", self.page).ok();
        match &self.page_box {
            Some(b) => json_box(&mut o, b),
            None => o.push_str("null"),
        }
        write!(o, ",\"rotate\":{},\"texts\":[", self.rotate).ok();
        for (i, t) in self.texts.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("{\"text\":");
            json_str(&mut o, &t.text);
            write!(
                o,
                ",\"x\":{},\"y\":{},\"endX\":{},\"endY\":{},\"size\":{},\"bbox\":",
                n(t.x),
                n(t.y),
                n(t.end_x),
                n(t.end_y),
                n(t.size)
            )
            .ok();
            json_box(&mut o, &t.bbox);
            write!(
                o,
                ",\"invisible\":{},\"color\":\"{}\",\"bold\":{},\"italic\":{}}}",
                t.invisible,
                hex(t.color),
                t.bold,
                t.italic
            )
            .ok();
        }
        o.push_str("],\"paths\":[");
        for (i, p) in self.paths.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("{\"d\":");
            json_str(&mut o, &p.svg_d());
            write!(
                o,
                ",\"stroke\":{},\"fill\":{},\"evenOdd\":{},\"width\":{},\"strokeColor\":\"{}\",\"fillColor\":\"{}\",\"fillPattern\":{},\"dashed\":{},\"dash\":[{}],\"bbox\":",
                p.stroke,
                p.fill,
                p.even_odd,
                n(p.line_width),
                hex(p.stroke_rgb),
                hex(p.fill_rgb),
                p.fill_pattern,
                p.dashed(),
                p.dash.iter().map(|v| n(*v)).collect::<Vec<_>>().join(",")
            )
            .ok();
            json_box(&mut o, &p.bbox);
            o.push('}');
        }
        o.push_str("],\"images\":[");
        for (i, im) in self.images.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            o.push_str("{\"bbox\":");
            json_box(&mut o, &im.bbox);
            write!(o, ",\"z\":{}}}", im.z).ok();
        }
        write!(o, "],\"pathsTruncated\":{}}}", self.paths_truncated).ok();
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_compact_and_finite() {
        assert_eq!(n(1.0), "1");
        assert_eq!(n(-0.0001), "0");
        assert_eq!(n(12.3456), "12.346");
        assert_eq!(n(f32::NAN), "0");
    }

    #[test]
    fn json_escapes_text() {
        let g = Geometry {
            page: 1,
            texts: vec![TextSpan {
                text: "a\"b\\\u{1}".into(),
                ..TextSpan::default()
            }],
            ..Geometry::default()
        };
        assert!(g.to_json().contains(r#""text":"a\"b\\\u0001""#));
    }
}
