//! Pages as pixels (`kerani::raster`, feature `raster`), on synthesized PDFs.
#![cfg(feature = "raster")]

use kerani::{png, RasterOptions};
use std::io::Write;

fn build_pdf(content: &[u8], resources: &str, extra: &[Vec<u8>]) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    let mut offsets = vec![0usize; 5 + extra.len()];
    buf.extend_from_slice(b"%PDF-1.7\n");
    offsets[1] = buf.len();
    buf.extend_from_slice(b"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n");
    offsets[2] = buf.len();
    buf.extend_from_slice(b"2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1>>\nendobj\n");
    offsets[3] = buf.len();
    write!(buf, "3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]/Contents 4 0 R/Resources<<{resources}>>>>\nendobj\n").unwrap();
    offsets[4] = buf.len();
    write!(buf, "4 0 obj\n<</Length {}>>\nstream\n", content.len()).unwrap();
    buf.extend_from_slice(content);
    buf.extend_from_slice(b"\nendstream\nendobj\n");
    for (i, o) in extra.iter().enumerate() {
        offsets[5 + i] = buf.len();
        writeln!(buf, "{} 0 obj", 5 + i).unwrap();
        buf.extend_from_slice(o);
        buf.extend_from_slice(b"\nendobj\n");
    }
    let xref = buf.len();
    write!(buf, "xref\n0 {}\n0000000000 65535 f \n", offsets.len()).unwrap();
    for off in offsets.iter().skip(1) {
        writeln!(buf, "{off:010} 00000 n ").unwrap();
    }
    write!(
        buf,
        "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF",
        offsets.len()
    )
    .unwrap();
    buf
}

/// RGB pixels of a PNG written by kerani (8-bit RGB, filter 0).
fn pixels(png: &[u8]) -> (u32, u32, Vec<u8>) {
    use std::io::Read;
    let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
    let mut idat = Vec::new();
    let mut i = 8;
    while i + 8 <= png.len() {
        let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
        if &png[i + 4..i + 8] == b"IDAT" {
            idat.extend_from_slice(&png[i + 8..i + 8 + len]);
        }
        i += 12 + len;
    }
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&idat[..])
        .read_to_end(&mut raw)
        .unwrap();
    let rows = raw
        .chunks_exact(w as usize * 3 + 1)
        .flat_map(|r| r[1..].to_vec())
        .collect();
    (w, h, rows)
}

fn at(p: &(u32, u32, Vec<u8>), x: u32, y: u32) -> [u8; 3] {
    let i = ((y * p.0 + x) * 3) as usize;
    [p.2[i], p.2[i + 1], p.2[i + 2]]
}

#[test]
fn fills_strokes_and_crops_in_page_order() {
    // A red box, a blue box over its right half, a thick green line on top.
    let content =
        b"1 0 0 rg 20 20 80 60 re f 0 0 1 rg 60 20 40 60 re f 0 1 0 RG 4 w 0 50 m 200 50 l S";
    let pdf = build_pdf(content, "", &[]);
    let p = pixels(
        &png(
            &pdf,
            1,
            &RasterOptions {
                dpi: 72.0,
                ..RasterOptions::default()
            },
        )
        .unwrap(),
    );
    assert_eq!((p.0, p.1), (200, 100));
    assert_eq!(at(&p, 5, 5), [255, 255, 255]); // page background
    assert_eq!(at(&p, 30, 30), [255, 0, 0]); // red, y down: page y 70
    assert_eq!(at(&p, 80, 30), [0, 0, 255]); // blue painted over red
    assert_eq!(at(&p, 150, 50), [0, 255, 0]); // the line across, on top
                                              // A crop at 144 dpi: points 60..100 x 20..40 from the top-left, 2 px per point.
    let opts = RasterOptions {
        dpi: 144.0,
        crop: Some([60.0, 20.0, 40.0, 20.0]),
        ..RasterOptions::default()
    };
    let c = pixels(&png(&pdf, 1, &opts).unwrap());
    assert_eq!((c.0, c.1), (80, 40));
    assert_eq!(at(&c, 40, 20), [0, 0, 255]);
    // Too many pixels is a limit error, not an allocation failure.
    let huge = RasterOptions {
        dpi: 72_000.0,
        ..RasterOptions::default()
    };
    assert!(matches!(png(&pdf, 1, &huge), Err(kerani::Error::Limit(_))));
}

#[test]
fn text_in_a_font_that_is_not_embedded_uses_the_fallback() {
    // A large black "I" (Helvetica, not embedded) at x 20..: its stem is ink.
    let content = b"BT /F1 80 Tf 20 20 Td (I) Tj ET";
    let font = b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_vec();
    let pdf = build_pdf(content, "/Font<</F1 5 0 R>>", &[font]);
    let p = pixels(
        &png(
            &pdf,
            1,
            &RasterOptions {
                dpi: 72.0,
                ..RasterOptions::default()
            },
        )
        .unwrap(),
    );
    // Helvetica's I: stem about 7..17 em/100 from the origin, cap height 72 % of 80.
    let ink = (20..60).filter(|&x| at(&p, x, 50)[0] < 64).count();
    assert!((5..=15).contains(&ink), "stem width {ink}");
    assert_eq!(at(&p, 100, 50), [255, 255, 255]);
}

#[test]
fn type3_glyphs_are_drawn_from_their_procedures() {
    // Glyph /sq: a filled 1000-unit square; FontMatrix 0.001, so 50 pt at size 50.
    let proc = b"1000 0 0 0 1000 1000 d1 0 0 1000 1000 re f";
    let mut charproc = format!("<</Length {}>>\nstream\n", proc.len()).into_bytes();
    charproc.extend_from_slice(proc);
    charproc.extend_from_slice(b"\nendstream");
    let font = b"<</Type/Font/Subtype/Type3/FontBBox[0 0 1000 1000]/FontMatrix[0.001 0 0 0.001 0 0]\
        /CharProcs<</sq 6 0 R>>/Encoding<</Differences[65/sq]>>/FirstChar 65/LastChar 65/Widths[1000]>>"
        .to_vec();
    let content = b"0 0 1 rg BT /F1 50 Tf 10 10 Td (AA) Tj ET";
    let pdf = build_pdf(content, "/Font<</F1 5 0 R>>", &[font, charproc]);
    let p = pixels(
        &png(
            &pdf,
            1,
            &RasterOptions {
                dpi: 72.0,
                ..RasterOptions::default()
            },
        )
        .unwrap(),
    );
    // Two blue squares side by side: x 10..60 and 60..110, page y 10..60 (image y 40..90).
    assert_eq!(at(&p, 35, 65), [0, 0, 255]);
    assert_eq!(at(&p, 85, 65), [0, 0, 255]);
    assert_eq!(at(&p, 135, 65), [255, 255, 255]);
}
