//! Page geometry (`kerani::geometry`): text spans and painted paths with
//! positions, on synthesized PDFs (no external files).

use kerani::{geometry, Document, Options, Seg};

/// A 1-page PDF (A4 landscape, /Rotate 0) with Helvetica as /F1, an ExtGState
/// /G1 setting line width 0.5 and a dash, and the given content.
fn build_pdf(content: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut offsets = [0u64; 7];
    let mut buf: Vec<u8> = Vec::new();
    writeln!(buf, "%PDF-1.4").unwrap();
    buf.extend_from_slice(b"%\xe2\xe3\xcf\xd3\n");
    offsets[1] = buf.len() as u64;
    writeln!(buf, "1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj").unwrap();
    offsets[2] = buf.len() as u64;
    writeln!(
        buf,
        "2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1/Rotate 90>>\nendobj"
    )
    .unwrap();
    offsets[4] = buf.len() as u64;
    writeln!(buf, "4 0 obj\n<</Length {}>>\nstream", content.len()).unwrap();
    buf.extend_from_slice(content);
    buf.extend_from_slice(b"\nendstream\nendobj\n");
    offsets[5] = buf.len() as u64;
    writeln!(
        buf,
        "5 0 obj\n<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>\nendobj"
    )
    .unwrap();
    offsets[6] = buf.len() as u64;
    writeln!(
        buf,
        "6 0 obj\n<</Type/ExtGState/LW 0.5/D [[3 1] 0]>>\nendobj"
    )
    .unwrap();
    offsets[3] = buf.len() as u64;
    writeln!(
        buf,
        "3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 842 595]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>/ExtGState<</G1 6 0 R>>>>>>\nendobj"
    )
    .unwrap();
    let xref_off = buf.len();
    writeln!(buf, "xref\n0 7").unwrap();
    buf.extend_from_slice(b"0000000000 65535 f \n");
    for &off in offsets.iter().skip(1) {
        writeln!(buf, "{off:010} 00000 n ").unwrap();
    }
    writeln!(
        buf,
        "trailer\n<</Size 7/Root 1 0 R>>\nstartxref\n{xref_off}\n%%EOF"
    )
    .unwrap();
    buf
}

fn page(content: &[u8]) -> kerani::Geometry {
    let mut g = geometry(&build_pdf(content), &Options::default()).expect("geometry");
    assert_eq!(g.len(), 1);
    g.remove(0)
}

#[test]
fn callout_drawn_in_pieces_is_one_span_with_a_box() {
    // "12.00" and "+0.05" shown separately one space apart, and a far label.
    let g = page(
        b"BT /F1 10 Tf 1 0 0 1 100 300 Tm (12.00) Tj 1 0 0 1 127.8 300 Tm (\\2610.05) Tj \
          1 0 0 1 400 300 Tm (CTF) Tj ET",
    );
    let texts: Vec<&str> = g.texts.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(texts, ["12.00 \u{b1}0.05", "CTF"]);
    let t = &g.texts[0];
    assert_eq!((t.x, t.y), (100.0, 300.0));
    assert!((t.size - 10.0).abs() < 1e-4);
    // Box: baseline -0.2 em to +0.8 em, start to end.
    assert!((t.bbox[1] - 298.0).abs() < 0.01 && (t.bbox[3] - 308.0).abs() < 0.01);
    assert!(t.bbox[2] > 150.0 && t.bbox[2] < 165.0, "end {:?}", t.bbox);
    assert_eq!(g.page_box, Some([0.0, 0.0, 842.0, 595.0]));
    assert_eq!(g.rotate, 90, "/Rotate is inherited from the Pages node");
}

#[test]
fn paths_are_in_page_space_with_paint_width_and_colour() {
    // A circle-ish closed curve stroked under a 2x CTM with width 0.25 → 0.5,
    // a filled red rectangle, and a dashed line from the ExtGState.
    let g = page(
        b"q 2 0 0 2 10 20 cm 0.25 w 0 0 1 RG 10 0 m 10 5.5 5.5 10 0 10 c h S Q \
          1 0 0 rg 50 50 20 10 re f \
          /G1 gs 0 0 m 100 0 l S",
    );
    assert_eq!(g.paths.len(), 3);
    let c = &g.paths[0];
    assert!(c.stroke && !c.fill && !c.dashed());
    assert_eq!(c.stroke_rgb, [0, 0, 255]);
    assert!((c.line_width - 0.5).abs() < 1e-5);
    assert_eq!(
        c.segs,
        vec![
            Seg::Move(30.0, 20.0),
            Seg::Curve(30.0, 31.0, 21.0, 40.0, 10.0, 40.0),
            Seg::Close
        ]
    );
    assert_eq!(c.bbox, [10.0, 20.0, 30.0, 40.0]);
    let r = &g.paths[1];
    assert!(r.fill && !r.stroke);
    assert_eq!(r.fill_rgb, [255, 0, 0]);
    assert_eq!(r.bbox, [50.0, 50.0, 70.0, 60.0]);
    assert_eq!(r.svg_d(), "M50 50 L70 50 L70 60 L50 60 Z");
    let d = &g.paths[2];
    assert!(d.dashed() && (d.line_width - 0.5).abs() < 1e-5);
}

#[test]
fn v_and_y_curves_take_the_implied_control_point() {
    let g = page(b"0 0 m 5 5 10 0 v 15 5 20 0 y S");
    assert_eq!(
        g.paths[0].segs,
        vec![
            Seg::Move(0.0, 0.0),
            Seg::Curve(0.0, 0.0, 5.0, 5.0, 10.0, 0.0),
            Seg::Curve(15.0, 5.0, 20.0, 0.0, 20.0, 0.0),
        ]
    );
}

#[test]
fn unpainted_paths_and_clips_are_not_reported() {
    let g = page(b"0 0 100 100 re W n 10 10 m 20 20 l S");
    assert_eq!(g.paths.len(), 1);
    assert_eq!(g.paths[0].bbox, [10.0, 10.0, 20.0, 20.0]);
}

#[test]
fn hostile_path_floods_are_bounded() {
    let mut c = Vec::new();
    for i in 0..200_000 {
        c.extend_from_slice(format!("{i} 0 m {i} 1 l ").as_bytes());
    }
    c.extend_from_slice(b"S BT /F1 9 Tf (ok) Tj ET");
    let g = page(&c);
    // One path truncated at the per-path segment cap; text still read.
    assert_eq!(g.paths.len(), 1);
    assert_eq!(g.paths[0].segs.len(), 1 << 16);
    assert_eq!(g.texts[0].text, "ok");
}

#[test]
fn json_has_the_documented_shape() {
    let g = page(b"BT /F1 10 Tf 1 0 0 1 100 300 Tm (A) Tj ET 0 0 m 1 1 l S");
    let j = g.to_json();
    assert!(j.starts_with("{\"page\":1,\"box\":[0,0,842,595],\"rotate\":90,\"texts\":[{\"text\":\"A\",\"x\":100,\"y\":300,"));
    assert!(j.contains("\"paths\":[{\"d\":\"M0 0 L1 1\",\"stroke\":true,\"fill\":false,\"evenOdd\":false,\"width\":1,\"strokeColor\":\"#000000\""));
    assert!(j.ends_with("\"pathsTruncated\":false}"));
}

#[test]
fn text_extraction_is_unchanged_by_path_tracking() {
    let pdf = build_pdf(b"BT /F1 10 Tf 1 0 0 1 100 300 Tm (Hello world) Tj ET 0 0 m 1 1 l S");
    let doc = Document::parse(&pdf).unwrap();
    assert_eq!(doc.extract_text(0, false).unwrap().trim(), "Hello world");
}
