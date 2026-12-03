//! A page (or part of one) as pixels: paths filled and stroked with
//! tiny-skia, text drawn from the glyph outlines of its embedded fonts
//! (TrueType, CFF, OpenType; see [`font`]), images (JPEG with zune-jpeg, the
//! others from their samples), in the page's paint order, on white. Output is
//! an RGB PNG.
//!
//! Text in fonts the PDF does not embed is drawn with a bundled fallback
//! (Liberation Sans); Type 3 glyphs from their procedures.
//!
//! What it does not do (yet): clipping, shadings (pattern fills are a light
//! gray), blend modes and transparency other than soft masks, JPEG 2000
//! images, and text in embedded Type 1 fonts or non-embedded composite fonts.
//! Enough to see a symbol set in a GD&T font, or a vector drawing, at any
//! resolution without a native renderer.

mod font;

use std::collections::HashMap;
use std::sync::Arc;

use crate::content::Seg;
use crate::geometry::Geometry;
use crate::reader::images::PageImage;
use crate::text::GlyphRun;
use crate::{Document, Error, Result};
use font::OutlineFont;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform};

/// What to draw.
#[derive(Debug, Clone)]
pub struct RasterOptions {
    /// Pixels per inch.
    pub dpi: f32,
    /// Part of the page to draw, in points from the top-left of the page as
    /// displayed (`/Rotate` applied): `[x, y, width, height]`. The whole page
    /// when `None`.
    pub crop: Option<[f32; 4]>,
    /// Refuse images larger than this many pixels (memory: 4 bytes each while
    /// drawing).
    pub max_pixels: u64,
}

impl Default for RasterOptions {
    fn default() -> Self {
        RasterOptions {
            dpi: 150.0,
            crop: None,
            max_pixels: 40_000_000,
        }
    }
}

/// Page space → displayed page (y down, top-left origin, `/Rotate` applied),
/// in points; and the displayed size.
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

/// `a` then `b` (row vectors: p · a · b).
fn mul(a: &[f32; 6], b: &[f32; 6]) -> [f32; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

fn ts(m: &[f32; 6]) -> Transform {
    Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5])
}

fn paint(rgb: [u8; 3]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    p.anti_alias = true;
    p
}

fn path_of(segs: &[Seg]) -> Option<tiny_skia::Path> {
    let mut b = PathBuilder::new();
    for s in segs {
        match *s {
            Seg::Move(x, y) => b.move_to(x, y),
            Seg::Line(x, y) => b.line_to(x, y),
            Seg::Curve(a, c, d, e, f, g) => b.cubic_to(a, c, d, e, f, g),
            Seg::Close => b.close(),
        }
    }
    b.finish()
}

/// Fonts loaded for this page, by font dictionary.
struct Fonts<'a> {
    doc: &'a lopdf::Document,
    loaded: HashMap<usize, Option<Arc<OutlineFont>>>,
}

impl Fonts<'_> {
    fn get(&mut self, run: &GlyphRun) -> Option<Arc<OutlineFont>> {
        let obj = run.font?;
        let key = obj as *const lopdf::Object as usize;
        let doc = self.doc;
        self.loaded
            .entry(key)
            .or_insert_with(|| OutlineFont::load(doc, obj, run.resolved.as_deref()).map(Arc::new))
            .clone()
    }
}

/// Collects the paths a Type 3 glyph procedure paints.
struct Type3Paths(Vec<crate::content::PaintedPath>);

impl crate::content::Sink for Type3Paths {
    fn text(&mut self, _run: crate::content::TextRun) -> crate::content::Advance {
        crate::content::Advance::default()
    }
    fn wants_paths(&self) -> bool {
        true
    }
    fn path(&mut self, p: crate::content::PaintedPath) {
        if self.0.len() < 10_000 {
            self.0.push(p);
        }
    }
}

/// A Type 3 font's glyphs: each code's procedure (by its `/Encoding`
/// `/Differences` name) run through the content interpreter, its paths
/// painted in the text's fill colour.
fn draw_type3(pix: &mut Pixmap, run: &GlyphRun, doc: &lopdf::Document, device: &[f32; 6]) {
    use lopdf::Object;
    let deref = |o: &'_ Object| -> Option<Object> {
        match o {
            Object::Reference(id) => doc.get_object(*id).ok().cloned(),
            o => Some(o.clone()),
        }
    };
    let (Some(Object::Dictionary(font)), Some(resolved)) = (run.font, run.resolved.as_deref())
    else {
        return;
    };
    let num = |o: &Object| match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    };
    let fm: Vec<f32> = match font.get(b"FontMatrix").ok().and_then(deref) {
        Some(Object::Array(a)) => a.iter().filter_map(num).collect(),
        _ => vec![0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
    };
    let Ok(fm) = <[f32; 6]>::try_from(fm) else {
        return;
    };
    let Some(Object::Dictionary(procs)) = font.get(b"CharProcs").ok().and_then(deref) else {
        return;
    };
    let mut names: HashMap<u32, Vec<u8>> = HashMap::new();
    if let Some(Object::Dictionary(enc)) = font.get(b"Encoding").ok().and_then(deref) {
        if let Some(Object::Array(diffs)) = enc.get(b"Differences").ok().and_then(deref) {
            let mut code = 0u32;
            for o in &diffs {
                match o {
                    Object::Integer(i) => code = (*i).clamp(0, 255) as u32,
                    Object::Name(n) => {
                        names.insert(code, n.clone());
                        code += 1;
                    }
                    _ => {}
                }
            }
        }
    }
    let p = run.paint;
    let to_device = mul(&p.matrix, device);
    let fill = paint(run.fill_rgb);
    let mut tx = 0.0f32;
    let mut budget = 4usize << 20;
    for (code, w, space) in resolved.glyphs(&run.bytes) {
        let proc = names
            .get(&code)
            .and_then(|n| procs.get(n).ok())
            .and_then(|o| match o {
                Object::Reference(id) => doc.get_object(*id).ok(),
                o => Some(o),
            });
        if let Some(Object::Stream(st)) = proc {
            let bytes = crate::reader::decode_stream(st, budget);
            budget = budget.saturating_sub(bytes.len());
            let text = [p.tfs * p.th, 0.0, 0.0, p.tfs, tx, p.rise];
            let m = mul(&mul(&fm, &text), &to_device);
            let mut sink = Type3Paths(Vec::new());
            crate::content::interpret(&bytes, m, &mut sink);
            for gp in sink.0 {
                let Some(path) = path_of(&gp.segs) else {
                    continue;
                };
                if gp.fill {
                    let rule = if gp.even_odd {
                        FillRule::EvenOdd
                    } else {
                        FillRule::Winding
                    };
                    pix.fill_path(&path, &fill, rule, Transform::identity(), None);
                }
                if gp.stroke {
                    let stroke = Stroke {
                        width: gp.line_width.max(1.0),
                        ..Stroke::default()
                    };
                    pix.stroke_path(&path, &fill, &stroke, Transform::identity(), None);
                }
            }
        }
        tx += (w * p.tfs + p.tc + if space { p.tw } else { 0.0 }) * p.th;
    }
}

fn draw_glyphs(pix: &mut Pixmap, run: &GlyphRun, fonts: &mut Fonts, device: &[f32; 6]) {
    if let Some(lopdf::Object::Dictionary(d)) = run.font {
        if matches!(d.get(b"Subtype"), Ok(lopdf::Object::Name(n)) if n == b"Type3") {
            draw_type3(pix, run, fonts.doc, device);
            return;
        }
    }
    let (Some(resolved), Some(font)) = (run.resolved.as_deref(), fonts.get(run)) else {
        return;
    };
    let p = run.paint;
    let fill = paint(run.fill_rgb);
    let fm = font.matrix();
    let to_device = mul(&p.matrix, device);
    let mut tx = 0.0f32;
    for (code, w, space) in resolved.glyphs(&run.bytes) {
        if let Some(outline) = font.outline(code) {
            let text = [p.tfs * p.th, 0.0, 0.0, p.tfs, tx, p.rise];
            let m = mul(&mul(&fm, &text), &to_device);
            if m.iter().all(|v| v.is_finite()) {
                pix.fill_path(&outline, &fill, FillRule::Winding, ts(&m), None);
            }
        }
        tx += (w * p.tfs + p.tc + if space { p.tw } else { 0.0 }) * p.th;
    }
}

/// RGBA pixels of a JPEG (gray, RGB or CMYK), at most `MAX_IMAGE_PIXELS`.
fn decode_jpeg(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default()
        .set_max_width(MAX_IMAGE_SIDE)
        .set_max_height(MAX_IMAGE_SIDE);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(data), opts);
    d.decode_headers().ok()?;
    let info = d.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let n = w as usize * h as usize;
    if n == 0 || n as u64 > MAX_IMAGE_PIXELS {
        return None;
    }
    let px = d.decode().ok()?;
    let mut out = Vec::with_capacity(n * 4);
    match px.len() / n {
        1 => px
            .iter()
            .take(n)
            .for_each(|&v| out.extend_from_slice(&[v, v, v, 255])),
        2 => px
            .as_chunks::<2>()
            .0
            .iter()
            .take(n)
            .for_each(|p| out.extend_from_slice(&[p[0], p[0], p[0], 255])),
        3 => px
            .as_chunks::<3>()
            .0
            .iter()
            .take(n)
            .for_each(|p| out.extend_from_slice(&[p[0], p[1], p[2], 255])),
        4 => px.as_chunks::<4>().0.iter().take(n).for_each(|p| {
            // CMYK as zune-jpeg gives it: naive conversion, as for PDF colours.
            let k = 255 - u32::from(p[3]);
            let c = |v: u8| ((255 - u32::from(v)) * k / 255) as u8;
            out.extend_from_slice(&[c(p[0]), c(p[1]), c(p[2]), 255]);
        }),
        _ => return None,
    }
    Some((w, h, out))
}

const MAX_IMAGE_SIDE: usize = 20_000;
const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// The samples of a decoded image as a tiny-skia pixmap (from its PNG or JPEG).
fn image_pixmap(im: &PageImage) -> Option<Pixmap> {
    let (w, h, rgba) = match im.format {
        Some("png") => crate::reader::png::decode_rgba(im.data.as_deref()?)?,
        Some("jpeg") => decode_jpeg(im.data.as_deref()?)?,
        _ => return None,
    };
    let mask = im
        .smask
        .as_deref()
        .and_then(|m| match im.smask_format {
            Some("png") => crate::reader::png::decode_rgba(m),
            Some("jpeg") => decode_jpeg(m),
            _ => None,
        })
        .filter(|(mw, mh, _)| (*mw, *mh) == (w, h));
    let mut pm = Pixmap::new(w, h)?;
    let data = pm.data_mut();
    for i in 0..(w as usize * h as usize) {
        let a = mask
            .as_ref()
            .map_or(255u32, |(_, _, m)| u32::from(m[i * 4]));
        for k in 0..3 {
            data[i * 4 + k] = (u32::from(rgba[i * 4 + k]) * a / 255) as u8;
        }
        data[i * 4 + 3] = a as u8;
    }
    Some(pm)
}

fn draw_image(pix: &mut Pixmap, pm: &Pixmap, matrix: &[f32; 6], device: &[f32; 6]) {
    // Image space: the unit square, row 0 at y = 1; the pixmap's row 0 is at
    // its top, y = 0 in pixel units.
    let (w, h) = (pm.width() as f32, pm.height() as f32);
    let unit = [1.0 / w, 0.0, 0.0, -1.0 / h, 0.0, 1.0];
    let m = mul(&mul(&unit, matrix), device);
    if !m.iter().all(|v| v.is_finite()) {
        return;
    }
    let pattern = tiny_skia::Pattern::new(
        pm.as_ref(),
        tiny_skia::SpreadMode::Pad,
        tiny_skia::FilterQuality::Bilinear,
        1.0,
        // fill_path applies its transform to the shader too
        Transform::identity(),
    );
    let paint = Paint {
        shader: pattern,
        anti_alias: true,
        ..Paint::default()
    };
    let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, w, h).map(PathBuilder::from_rect);
    if let Some(r) = rect {
        pix.fill_path(&r, &paint, FillRule::Winding, ts(&m), None);
    }
}

/// Draw a page's display list into an RGB image.
fn render(
    g: &Geometry,
    glyphs: &[GlyphRun],
    images: &[PageImage],
    fonts: &mut Fonts,
    opts: &RasterOptions,
) -> Result<(u32, u32, Vec<u8>)> {
    let (page, pw, ph) = page_transform(g);
    let [cx, cy, cw, ch] = opts.crop.unwrap_or([0.0, 0.0, pw, ph]);
    let s = opts.dpi / 72.0;
    if !(s.is_finite() && s > 0.0 && cw > 0.0 && ch > 0.0) {
        return Err(Error::Unsupported("bad resolution or crop".into()));
    }
    let (w, h) = ((cw * s).ceil() as u32, (ch * s).ceil() as u32);
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > opts.max_pixels {
        return Err(Error::Limit(format!("{w}x{h} pixels is over the limit")));
    }
    let device = mul(&page, &[s, 0.0, 0.0, s, -cx * s, -cy * s]);
    let mut pix = Pixmap::new(w, h).ok_or_else(|| Error::Limit("pixmap".into()))?;
    pix.fill(tiny_skia::Color::WHITE);

    let by_id: HashMap<(u32, u16), &PageImage> = images
        .iter()
        .filter_map(|im| im.object_id.map(|id| ((id.0, id.1), im)))
        .collect();
    let mut decoded: HashMap<(u32, u16), Option<Pixmap>> = HashMap::new();
    let mut uses = g.images.iter().peekable();
    let mut runs = glyphs.iter().peekable();
    let hatch = paint([200, 200, 200]);
    let pixel = 1.0 / s; // one device pixel in page units
    for z in 0..=g.paths.len() {
        // Images and text painted before path z.
        while let Some(u) = uses.next_if(|u| u.z <= z) {
            if let Some(im) = by_id.get(&u.object) {
                let pm = decoded.entry(u.object).or_insert_with(|| image_pixmap(im));
                if let Some(pm) = pm {
                    draw_image(&mut pix, pm, &u.matrix, &device);
                }
            }
        }
        while let Some(r) = runs.next_if(|r| r.z <= z) {
            draw_glyphs(&mut pix, r, fonts, &device);
        }
        let Some(p) = g.paths.get(z) else { break };
        let Some(path) = path_of(&p.segs) else {
            continue;
        };
        let t = ts(&device);
        if p.fill {
            let rule = if p.even_odd {
                FillRule::EvenOdd
            } else {
                FillRule::Winding
            };
            let fill = if p.fill_pattern {
                hatch.clone()
            } else {
                paint(p.fill_rgb)
            };
            pix.fill_path(&path, &fill, rule, t, None);
        }
        if p.stroke {
            let stroke = Stroke {
                width: p.line_width.max(pixel),
                dash: if p.dashed() {
                    StrokeDash::new(p.dash.clone(), 0.0)
                } else {
                    None
                },
                ..Stroke::default()
            };
            pix.stroke_path(&path, &paint(p.stroke_rgb), &stroke, t, None);
        }
    }
    // Premultiplied RGBA on opaque white: alpha is 255 everywhere.
    let rgb = pix
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    Ok((w, h, rgb))
}

impl Document {
    /// Page `idx` (0-based), or part of it, as an RGB PNG; see the module
    /// docs. Text is only drawn when the document was parsed with
    /// [`Document::parse_for_drawing`] (other parses drop font programs).
    pub fn page_png(&self, idx: usize, opts: &RasterOptions) -> Result<Vec<u8>> {
        let page_id = self.page_id(idx)?;
        let (g, glyphs) =
            crate::text::page_display_list(self.lo(), self.shared(), page_id, idx + 1)?;
        let mut budget = 64usize << 20;
        let images = self.page_images_with(idx, &mut budget, true)?.images;
        let mut fonts = Fonts {
            doc: self.lo(),
            loaded: HashMap::new(),
        };
        let (w, h, rgb) = render(&g, &glyphs, &images, &mut fonts, opts)?;
        crate::reader::png::encode_samples(w, h, 3, 8, &rgb, false, usize::MAX)
            .map_err(|_| Error::Unsupported("PNG encoding failed".into()))
    }
}
