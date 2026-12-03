//! A page as SVG, drawn from its [`Geometry`] and images: every stroked and
//! filled path with its width, colour and dash, the text as SVG text placed
//! and stretched to the width the PDF gives it, and the images (JPEG as
//! stored, the others as PNG). Enough to show an engineering drawing or a
//! scan in a browser without a rasteriser, and to put marks on it in page
//! coordinates.
//!
//! What it does not do: draw glyph outlines (text uses a generic sans-serif
//! font, so a symbol set in a GD&T or other symbol font does not look right),
//! clipping, shadings and patterns (painted as their operand colour),
//! transparency, and JPEG 2000 images (no browser but Safari shows them).
//! Images and paths are drawn in the page's order; text is drawn last, over
//! both.

use crate::geometry::{Geometry, PathItem};
use crate::reader::images::PageImage;
use crate::{Document, Result};
use std::fmt::Write as _;

/// What to include.
#[derive(Debug, Clone)]
pub struct SvgOptions {
    /// Embed images (as `data:` URIs). Needs the document parsed with
    /// [`Document::parse_keeping_images`]; otherwise there are none to embed.
    pub images: bool,
    /// Bytes of image data embedded at most (before base64).
    pub image_budget: usize,
    /// Thinnest stroke drawn, in page units: a zero-width PDF line is "the
    /// thinnest line the device can draw", which SVG has no word for.
    pub min_stroke: f32,
}

impl Default for SvgOptions {
    fn default() -> Self {
        SvgOptions {
            images: true,
            image_budget: 32 << 20,
            min_stroke: 0.25,
        }
    }
}

/// Page space (y up) to SVG space (y down, origin at the top-left of the
/// page as displayed, `/Rotate` applied): `[a, b, c, d, e, f]` with
/// `u = a·x + c·y + e`, `v = b·x + d·y + f`. Also returns the SVG size.
fn page_transform(g: &Geometry) -> ([f32; 6], f32, f32) {
    let [x0, y0, x1, y1] = g.page_box.unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let (w, h) = ((x1 - x0).abs(), (y1 - y0).abs());
    match g.rotate.rem_euclid(360) {
        90 => ([0.0, 1.0, 1.0, 0.0, -y0, -x0], h, w),
        180 => ([-1.0, 0.0, 0.0, 1.0, x1, -y0], w, h),
        270 => ([0.0, -1.0, -1.0, 0.0, y1, x1], h, w),
        _ => ([1.0, 0.0, 0.0, -1.0, -x0, y1], w, h),
    }
}

fn apply(m: &[f32; 6], x: f32, y: f32) -> (f32, f32) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// A number with at most 3 decimals and no trailing zeros.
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

fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // Control characters are not allowed in XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => out.push(' '),
            '\u{FFFE}' | '\u{FFFF}' => out.push(' '),
            c => out.push(c),
        }
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let b = [c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)];
        let v = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(v >> 18) as usize & 63] as char);
        out.push(T[(v >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(v >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[v as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn path_element(out: &mut String, p: &PathItem, min_stroke: f32) {
    out.push_str("<path d=\"");
    out.push_str(&p.svg_d());
    out.push('"');
    if p.fill && p.fill_pattern {
        // The pattern's own cells are not drawn: section hatching, the usual
        // pattern on a drawing, stands in for any of them.
        out.push_str(" fill=\"url(#kerani-hatch)\"");
        if p.even_odd {
            out.push_str(" fill-rule=\"evenodd\"");
        }
    } else if p.fill {
        if p.fill_rgb != [0, 0, 0] {
            write!(out, " fill=\"{}\"", hex(p.fill_rgb)).ok();
        }
        if p.even_odd {
            out.push_str(" fill-rule=\"evenodd\"");
        }
    } else {
        out.push_str(" fill=\"none\"");
    }
    if p.stroke {
        write!(
            out,
            " stroke=\"{}\" stroke-width=\"{}\"",
            hex(p.stroke_rgb),
            n(p.line_width.max(min_stroke))
        )
        .ok();
        if p.dashed() {
            let d: Vec<String> = p.dash.iter().map(|v| n(*v)).collect();
            write!(out, " stroke-dasharray=\"{}\"", d.join(" ")).ok();
        }
    }
    out.push_str("/>\n");
}

fn mime_of(format: &str) -> Option<&'static str> {
    match format {
        "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        _ => None,
    }
}

/// `<image …` placed by `m` (image space: the unit square with row 0 at
/// y = 1; SVG draws an image from its top-left downwards, hence the flip).
fn image_tag(out: &mut String, m: &[f64; 6], mime: &str, data: &[u8], extra: &str) {
    writeln!(
        out,
        "<image width=\"1\" height=\"1\" preserveAspectRatio=\"none\" transform=\"matrix({} {} {} {} {} {}) matrix(1 0 0 -1 0 1)\"{extra} href=\"data:{mime};base64,{}\"/>",
        n(m[0] as f32),
        n(m[1] as f32),
        n(m[2] as f32),
        n(m[3] as f32),
        n(m[4] as f32),
        n(m[5] as f32),
        base64(data)
    )
    .ok();
}

fn image_element(
    out: &mut String,
    k: usize,
    im: &PageImage,
    matrix: &[f64; 6],
    budget: &mut usize,
) {
    let (Some(data), Some(mime)) = (&im.data, im.format.and_then(mime_of)) else {
        return;
    };
    let mask = im.smask.as_deref().zip(im.smask_format.and_then(mime_of));
    let need = data.len() + mask.map_or(0, |(d, _)| d.len());
    if need > *budget {
        return;
    }
    *budget -= need;
    let mut extra = String::new();
    if let Some((mdata, mmime)) = mask {
        // The soft mask as a luminance mask (white is opaque, as in PDF). Its
        // content is in the user space of the image element, transform
        // included: the unit square the image itself fills.
        writeln!(
            out,
            "<mask id=\"kerani-m{k}\" maskUnits=\"userSpaceOnUse\" x=\"0\" y=\"0\" width=\"1\" height=\"1\">\
             <image width=\"1\" height=\"1\" preserveAspectRatio=\"none\" href=\"data:{mmime};base64,{}\"/></mask>",
            base64(mdata)
        )
        .ok();
        extra = format!(" mask=\"url(#kerani-m{k})\"");
    }
    image_tag(out, matrix, mime, data, &extra);
}

/// The page as an SVG document; `images` are the page's images (see
/// [`Document::page_images_with`]), drawn under the paths.
pub fn render(g: &Geometry, images: &[PageImage], opts: &SvgOptions) -> String {
    let (m, w, h) = page_transform(g);
    let mut out = String::with_capacity(96 * (g.paths.len() + g.texts.len()) + 512);
    write!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\">\n\
         <rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>\n",
        w = n(w),
        h = n(h)
    )
    .ok();
    writeln!(
        out,
        "<g transform=\"matrix({} {} {} {} {} {})\" stroke-linejoin=\"round\">",
        n(m[0]),
        n(m[1]),
        n(m[2]),
        n(m[3]),
        n(m[4]),
        n(m[5])
    )
    .ok();
    if g.paths.iter().any(|p| p.fill && p.fill_pattern) {
        out.push_str(
            "<defs><pattern id=\"kerani-hatch\" patternUnits=\"userSpaceOnUse\" width=\"3\" height=\"3\" patternTransform=\"rotate(45)\">\
             <line x1=\"0\" y1=\"0\" x2=\"0\" y2=\"3\" stroke=\"#000000\" stroke-width=\"0.3\"/></pattern></defs>\n",
        );
    }
    let mut budget = opts.image_budget;
    let by_id: std::collections::HashMap<(u32, u16), &PageImage> = images
        .iter()
        .filter_map(|im| im.object_id.map(|id| ((id.0, id.1), im)))
        .collect();
    // Images in paint order: each before the first path painted after it.
    let mut uses = g.images.iter().enumerate().peekable();
    let mut draw_until = |out: &mut String, z: usize| {
        while let Some((k, u)) = uses.next_if(|(_, u)| u.z <= z) {
            if let (true, Some(im)) = (opts.images, by_id.get(&u.object)) {
                let m = u.matrix.map(f64::from);
                image_element(out, k, im, &m, &mut budget);
            }
        }
    };
    for (i, p) in g.paths.iter().enumerate() {
        draw_until(&mut out, i);
        path_element(&mut out, p, opts.min_stroke);
    }
    draw_until(&mut out, usize::MAX);
    out.push_str("</g>\n<g font-family=\"Arial, Helvetica, sans-serif\">\n");
    for t in g
        .texts
        .iter()
        .filter(|t| !t.invisible && !t.text.is_empty())
    {
        let (u, v) = apply(&m, t.x, t.y);
        let (ue, ve) = apply(&m, t.end_x, t.end_y);
        let len = (ue - u).hypot(ve - v);
        let angle = (ve - v).atan2(ue - u).to_degrees();
        write!(
            out,
            "<text x=\"{}\" y=\"{}\" font-size=\"{}\"",
            n(u),
            n(v),
            n(t.size)
        )
        .ok();
        if t.color != [0, 0, 0] {
            write!(out, " fill=\"{}\"", hex(t.color)).ok();
        }
        if t.bold {
            out.push_str(" font-weight=\"bold\"");
        }
        if t.italic {
            out.push_str(" font-style=\"italic\"");
        }
        if angle.abs() > 0.05 {
            write!(out, " transform=\"rotate({} {} {})\"", n(angle), n(u), n(v)).ok();
        }
        if len > 0.01 {
            write!(
                out,
                " textLength=\"{}\" lengthAdjust=\"spacingAndGlyphs\"",
                n(len)
            )
            .ok();
        }
        out.push('>');
        escape(&mut out, &t.text);
        out.push_str("</text>\n");
    }
    out.push_str("</g>\n</svg>\n");
    out
}

impl Document {
    /// Page `idx` (0-based) as SVG; see the module docs.
    pub fn page_svg(&self, idx: usize, opts: &SvgOptions) -> Result<String> {
        let g = self.page_geometry(idx)?;
        let images = if opts.images {
            let mut budget = opts.image_budget;
            self.page_images_with(idx, &mut budget, true)?.images
        } else {
            Vec::new()
        };
        Ok(render(&g, &images, opts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn rotation_maps_the_page_box_onto_the_svg() {
        for rotate in [0, 90, 180, 270] {
            let g = Geometry {
                page_box: Some([10.0, 20.0, 110.0, 220.0]),
                rotate,
                ..Geometry::default()
            };
            let (m, w, h) = page_transform(&g);
            let corners = [(10.0, 20.0), (110.0, 20.0), (10.0, 220.0), (110.0, 220.0)];
            let mapped: Vec<(f32, f32)> = corners.iter().map(|&(x, y)| apply(&m, x, y)).collect();
            for &(u, v) in &mapped {
                assert!(
                    (0.0..=w).contains(&u) && (0.0..=h).contains(&v),
                    "{rotate}: {u},{v}"
                );
            }
            // The page's top-left (x0, y1) lands where /Rotate turns it.
            let tl = apply(&m, 10.0, 220.0);
            let want = match rotate {
                0 => (0.0, 0.0),
                90 => (w, 0.0),
                180 => (w, h),
                _ => (0.0, h),
            };
            assert_eq!(tl, want, "rotate {rotate}");
        }
    }

    #[test]
    fn text_is_escaped() {
        let mut s = String::new();
        escape(&mut s, "a<b & \"c\"\u{1}");
        assert_eq!(s, "a&lt;b &amp; &quot;c&quot; ");
    }
}
