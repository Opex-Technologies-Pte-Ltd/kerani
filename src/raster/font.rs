//! Glyph outlines of embedded fonts: TrueType (`/FontFile2`), CFF
//! (`/FontFile3` with `/Type1C` or `/CIDFontType0C`) and OpenType
//! (`/FontFile3 /OpenType`), read with ttf-parser. A character code (or the
//! CID of a composite font) is mapped to a glyph as ISO 32000-2 9.6.5 and
//! 9.7.4 describe. A simple font that is not embedded is drawn with the
//! bundled fallback (Liberation Sans, metric-compatible with Arial and
//! Helvetica; bold and italic from the font's name). Type 1 (`/FontFile`)
//! programs and non-embedded composite fonts have no outlines here; Type 3
//! fonts are drawn by the renderer from their glyph procedures.

use lopdf::{Dictionary, Document as LoDoc, Object};
use std::collections::HashMap;
use ttf_parser::{GlyphId, OutlineBuilder, PlatformId};

use crate::reader::{decode_stream, MAX_STREAM_BYTES};
use crate::text::font::ResolvedFont;

fn deref<'a>(doc: &'a LoDoc, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(id) => doc.get_object(*id).unwrap_or(o),
        _ => o,
    }
}

fn dict<'a>(doc: &'a LoDoc, d: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    match deref(doc, d.get(key).ok()?) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn name<'a>(doc: &'a LoDoc, d: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    match deref(doc, d.get(key).ok()?) {
        Object::Name(n) => Some(n.as_slice()),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A sfnt (TrueType or OpenType): parsed with `Face`.
    Sfnt,
    /// A bare CFF font program.
    Cff,
}

/// How codes / CIDs become glyph ids.
enum GidMap {
    /// Composite font: CID → GID through a table (`CIDToGIDMap` stream, or a
    /// CID-keyed CFF's charset); identity when `None`.
    Cid(Option<HashMap<u32, u16>>),
    /// Simple font: per code (0..=255), a glyph found by name or Unicode.
    Simple(Box<[Option<u16>; 256]>),
}

/// An embedded font program and the code → glyph map, ready to give outlines.
pub struct OutlineFont {
    data: std::borrow::Cow<'static, [u8]>,
    kind: Kind,
    gids: GidMap,
    /// Glyph units → text space (`1/unitsPerEm`, or the CFF FontMatrix).
    matrix: [f32; 6],
}

/// Collects an outline into a tiny-skia path, in glyph units.
struct ToPath(tiny_skia::PathBuilder);

impl OutlineBuilder for ToPath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

impl OutlineFont {
    /// The font of `font_obj` (a font dictionary), or `None` when it has no
    /// embedded program that can be read here.
    pub fn load(doc: &LoDoc, font_obj: &Object, resolved: Option<&ResolvedFont>) -> Option<Self> {
        let top = match font_obj {
            Object::Dictionary(d) => d,
            _ => return None,
        };
        let composite = name(doc, top, b"Subtype") == Some(b"Type0");
        // The descendant CIDFont of a Type0 font carries the descriptor.
        let font = if composite {
            match deref(doc, top.get(b"DescendantFonts").ok()?) {
                Object::Array(a) => match deref(doc, a.first()?) {
                    Object::Dictionary(d) => d,
                    _ => return None,
                },
                _ => return None,
            }
        } else {
            top
        };
        let desc = dict(doc, font, b"FontDescriptor");
        let file = desc.and_then(|d| {
            ["FontFile2", "FontFile3", "FontFile"]
                .iter()
                .find(|k| d.has(k.as_bytes()))
        });
        if file.is_none() || file == Some(&"FontFile") {
            // Not embedded (or Type 1, which is not read here): a simple font
            // gets the fallback; Type 3 fonts are drawn elsewhere.
            if composite || file.is_some() || name(doc, top, b"Subtype") == Some(b"Type3") {
                return None;
            }
            return Self::fallback(doc, top, resolved);
        }
        let desc = desc?;
        let (stream, kind) = if let Ok(o) = desc.get(b"FontFile2") {
            (deref(doc, o), Kind::Sfnt)
        } else if let Ok(o) = desc.get(b"FontFile3") {
            let s = deref(doc, o);
            let sub = match s {
                Object::Stream(st) => name(doc, &st.dict, b"Subtype"),
                _ => None,
            };
            (
                s,
                if sub == Some(b"OpenType") {
                    Kind::Sfnt
                } else {
                    Kind::Cff
                },
            )
        } else {
            return None;
        };
        let Object::Stream(stream) = stream else {
            return None;
        };
        let data: std::borrow::Cow<'static, [u8]> =
            decode_stream(stream, MAX_STREAM_BYTES).into_owned().into();
        // An OpenType wrapper is sometimes labelled Type1C, and the reverse.
        let kind = if data.starts_with(b"OTTO")
            || data.starts_with(&[0, 1, 0, 0])
            || data.starts_with(b"true")
        {
            Kind::Sfnt
        } else {
            kind
        };
        let mut f = OutlineFont {
            data,
            kind,
            gids: GidMap::Cid(None),
            matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
        };
        match kind {
            Kind::Sfnt => {
                let face = ttf_parser::Face::parse(&f.data, 0).ok()?;
                let u = 1.0 / f32::from(face.units_per_em().max(1));
                f.matrix = [u, 0.0, 0.0, u, 0.0, 0.0];
            }
            Kind::Cff => {
                let cff = ttf_parser::cff::Table::parse(&f.data)?;
                let m = cff.matrix();
                f.matrix = [m.sx, m.ky, m.kx, m.sy, m.tx, m.ty];
            }
        }
        f.gids = if composite {
            GidMap::Cid(f.cid_map(doc, font))
        } else {
            GidMap::Simple(f.simple_map(doc, top, desc, resolved))
        };
        Some(f)
    }

    /// The bundled fallback for a simple font that is not embedded.
    fn fallback(doc: &LoDoc, top: &Dictionary, resolved: Option<&ResolvedFont>) -> Option<Self> {
        use crate::text::font::{BOLD, ITALIC};
        static REGULAR: &[u8] = include_bytes!("../data/fonts/KeraniFallbackSans-Regular.ttf");
        static BOLD_FONT: &[u8] = include_bytes!("../data/fonts/KeraniFallbackSans-Bold.ttf");
        let style = resolved.map_or(0, ResolvedFont::style);
        let data = if style & BOLD != 0 {
            BOLD_FONT
        } else {
            REGULAR
        };
        let face = ttf_parser::Face::parse(data, 0).ok()?;
        let u = 1.0 / f32::from(face.units_per_em().max(1));
        // Italic: slant the upright face by about 12 degrees.
        let slant = if style & ITALIC != 0 { 0.21 * u } else { 0.0 };
        let mut f = OutlineFont {
            data: std::borrow::Cow::Borrowed(data),
            kind: Kind::Sfnt,
            gids: GidMap::Cid(None),
            matrix: [u, 0.0, slant, u, 0.0, 0.0],
        };
        // No font file: names and Unicode are all there is (no symbolic cmap).
        let empty = Dictionary::new();
        f.gids = GidMap::Simple(f.simple_map(doc, top, &empty, resolved));
        Some(f)
    }

    /// CID → GID for a composite font; `None` = identity.
    fn cid_map(&self, doc: &LoDoc, font: &Dictionary) -> Option<HashMap<u32, u16>> {
        if self.kind == Kind::Cff {
            // A CID-keyed CFF lists the CID of every glyph in its charset.
            let cff = ttf_parser::cff::Table::parse(&self.data)?;
            let n = cff.number_of_glyphs();
            let mut map = HashMap::new();
            for g in 0..n {
                if let Some(cid) = cff.glyph_cid(GlyphId(g)) {
                    map.entry(u32::from(cid)).or_insert(g);
                }
            }
            return (!map.is_empty()).then_some(map);
        }
        // CIDFontType2: /CIDToGIDMap is /Identity (the default) or a stream of
        // big-endian glyph ids indexed by CID.
        match deref(doc, font.get(b"CIDToGIDMap").ok()?) {
            Object::Stream(s) => {
                let b = decode_stream(s, 2 << 17);
                Some(
                    b.as_chunks::<2>()
                        .0
                        .iter()
                        .enumerate()
                        .map(|(cid, g)| (cid as u32, u16::from_be_bytes([g[0], g[1]])))
                        .collect(),
                )
            }
            _ => None,
        }
    }

    /// Code → glyph for each of the 256 codes of a simple font.
    fn simple_map(
        &self,
        doc: &LoDoc,
        top: &Dictionary,
        desc: &Dictionary,
        resolved: Option<&ResolvedFont>,
    ) -> Box<[Option<u16>; 256]> {
        let mut out = Box::new([None; 256]);
        // Glyph names from /Encoding /Differences.
        let mut names: HashMap<u8, Vec<u8>> = HashMap::new();
        let enc = top.get(b"Encoding").ok().map(|o| deref(doc, o));
        if let Some(Object::Dictionary(e)) = enc {
            if let Ok(Object::Array(diffs)) = e.get(b"Differences").map(|o| deref(doc, o)) {
                let mut code = 0i64;
                for o in diffs {
                    match deref(doc, o) {
                        Object::Integer(i) => code = *i,
                        Object::Name(n) => {
                            if (0..256).contains(&code) {
                                names.insert(code as u8, n.clone());
                            }
                            code += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
        let flags = match desc.get(b"Flags").map(|o| deref(doc, o)) {
            Ok(Object::Integer(i)) => *i,
            _ => 0,
        };
        let symbolic = flags & 4 != 0;
        let unicode = |code: u8| -> Option<char> {
            let s = resolved?.decode(&[code]);
            let mut it = s.chars();
            let c = it.next()?;
            it.next().is_none().then_some(c)
        };
        match self.kind {
            Kind::Sfnt => {
                let Ok(face) = ttf_parser::Face::parse(&self.data, 0) else {
                    return out;
                };
                let subtables: Vec<_> = face
                    .tables()
                    .cmap
                    .map(|c| c.subtables.into_iter().collect())
                    .unwrap_or_default();
                let lookup = |pid: PlatformId, eid: u16, cp: u32| {
                    subtables
                        .iter()
                        .find(|t| t.platform_id == pid && t.encoding_id == eid)
                        .and_then(|t| t.glyph_index(cp))
                        .map(|g| g.0)
                };
                for code in 0..=255u8 {
                    let c = u32::from(code);
                    let by_name = || {
                        let n = names.get(&code)?;
                        face.glyph_index_by_name(std::str::from_utf8(n).ok()?)
                            .map(|g| g.0)
                    };
                    let by_unicode = || {
                        let u = unicode(code)?;
                        lookup(PlatformId::Windows, 1, u as u32)
                            .or_else(|| lookup(PlatformId::Unicode, 3, u as u32))
                            .or_else(|| face.glyph_index(u).map(|g| g.0))
                    };
                    let symbol = || {
                        [c, 0xF000 | c, 0xF100 | c, 0xF200 | c]
                            .into_iter()
                            .find_map(|cp| lookup(PlatformId::Windows, 0, cp))
                            .or_else(|| lookup(PlatformId::Macintosh, 0, c))
                    };
                    out[code as usize] = if symbolic && names.is_empty() {
                        symbol().or_else(by_unicode)
                    } else {
                        by_name().or_else(by_unicode).or_else(symbol)
                    }
                    .filter(|g| *g != 0);
                }
            }
            Kind::Cff => {
                let Some(cff) = ttf_parser::cff::Table::parse(&self.data) else {
                    return out;
                };
                for code in 0..=255u8 {
                    let by_name = |n: &[u8]| {
                        cff.glyph_index_by_name(std::str::from_utf8(n).ok()?)
                            .map(|g| g.0)
                    };
                    let g = names
                        .get(&code)
                        .and_then(|n| by_name(n))
                        .or_else(|| {
                            let u = unicode(code)?;
                            crate::text::agl::char_to_glyph(u).and_then(|n| by_name(n.as_bytes()))
                        })
                        .or_else(|| cff.glyph_index(code).map(|g| g.0));
                    out[code as usize] = g.filter(|g| *g != 0);
                }
            }
        }
        out
    }

    /// Glyph units → text space.
    pub fn matrix(&self) -> [f32; 6] {
        self.matrix
    }

    /// The outline of the glyph for `code` (simple fonts) or CID (composite
    /// fonts), in glyph units; `None` for a blank or missing glyph.
    pub fn outline(&self, code: u32) -> Option<tiny_skia::Path> {
        let gid = match &self.gids {
            GidMap::Cid(None) => u16::try_from(code).ok()?,
            GidMap::Cid(Some(m)) => *m.get(&code)?,
            GidMap::Simple(t) => (*t.get(code as usize)?)?,
        };
        let mut b = ToPath(tiny_skia::PathBuilder::new());
        match self.kind {
            Kind::Sfnt => {
                ttf_parser::Face::parse(&self.data, 0)
                    .ok()?
                    .outline_glyph(GlyphId(gid), &mut b)?;
            }
            Kind::Cff => {
                ttf_parser::cff::Table::parse(&self.data)?
                    .outline(GlyphId(gid), &mut b)
                    .ok()?;
            }
        }
        b.0.finish()
    }
}
