//! Pages as SVG (`kerani::svg`) and the image decoding behind it, on
//! synthesized PDFs (no external files).

use kerani::{svg, Document, SvgOptions};
use std::io::Write;

/// A 1-page PDF. Object 1 is the catalog, 2 the page tree, 3 the page, 4 its
/// content; `extra` are objects 5, 6, … `page_extra` goes into the page
/// dictionary, `resources` into its /Resources.
fn build_pdf(content: &[u8], extra: &[Vec<u8>], resources: &str, page_extra: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    let mut offsets = vec![0usize; 5 + extra.len()];
    buf.extend_from_slice(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n");
    offsets[1] = buf.len();
    buf.extend_from_slice(b"1 0 obj\n<</Type/Catalog/Pages 2 0 R>>\nendobj\n");
    offsets[2] = buf.len();
    buf.extend_from_slice(b"2 0 obj\n<</Type/Pages/Kids[3 0 R]/Count 1>>\nendobj\n");
    offsets[3] = buf.len();
    write!(
        buf,
        "3 0 obj\n<</Type/Page/Parent 2 0 R/MediaBox[0 0 842 595]/Contents 4 0 R/Resources<<{resources}>>{page_extra}>>\nendobj\n"
    )
    .unwrap();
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

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut o = format!("<<{dict}/Length {}>>\nstream\n", data.len()).into_bytes();
    o.extend_from_slice(data);
    o.extend_from_slice(b"\nendstream");
    o
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(data).unwrap();
    z.finish().unwrap()
}

const FONTS: &str = "/Font<</F1 5 0 R/F2 6 0 R>>";

fn fonts() -> Vec<Vec<u8>> {
    vec![
        b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>".to_vec(),
        b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica-Bold/Encoding/WinAnsiEncoding>>".to_vec(),
    ]
}

#[test]
fn drawing_lines_text_and_hatching() {
    let content = b"0 0 1 RG 0.5 w [3 1] 0 d 100 100 m 300 100 l S [] 0 d \
        /Pattern cs /P1 scn 100 200 50 20 re f \
        BT /F1 10 Tf 1 0 0 1 100 400 Tm (NOTES) Tj ET \
        BT /F2 10 Tf 1 0 0 1 100 420 Tm (TITLE) Tj ET \
        BT 3 Tr /F1 10 Tf 1 0 0 1 100 440 Tm (HIDDEN) Tj ET";
    let pdf = build_pdf(content, &fonts(), FONTS, "");
    let s = svg(&pdf, 1, &SvgOptions::default()).expect("svg");
    assert!(s.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 842 595\""));
    // The dashed blue line keeps its pattern; the solid one after `[] 0 d` would not.
    assert!(s.contains("<path d=\"M100 100 L300 100\" fill=\"none\" stroke=\"#0000ff\" stroke-width=\"0.5\" stroke-dasharray=\"3 1\"/>"), "{s}");
    // A pattern fill is drawn as hatching, not as solid black.
    assert!(s.contains("<pattern id=\"kerani-hatch\""));
    assert!(s.contains("fill=\"url(#kerani-hatch)\""));
    // Text: page y 400 is 595 - 400 = 195 from the top; bold from the font name;
    // invisible text (3 Tr) is not drawn.
    assert!(
        s.contains("<text x=\"100\" y=\"195\" font-size=\"10\" textLength="),
        "{s}"
    );
    assert!(s.contains("font-weight=\"bold\""));
    assert!(s.contains(">NOTES</text>") && s.contains(">TITLE</text>"));
    assert!(!s.contains("HIDDEN"));
    // The geometry still reports the invisible text, flagged.
    let g = Document::parse(&pdf).unwrap().page_geometry(0).unwrap();
    let hidden = g.texts.iter().find(|t| t.text == "HIDDEN").unwrap();
    assert!(hidden.invisible);
    assert!(g.texts.iter().find(|t| t.text == "TITLE").unwrap().bold);
}

#[test]
fn rotated_page_turns_the_svg() {
    let content = b"BT /F1 10 Tf 1 0 0 1 100 400 Tm (ROT) Tj ET";
    let pdf = build_pdf(content, &fonts(), FONTS, "/Rotate 90");
    let s = svg(&pdf, 1, &SvgOptions::default()).unwrap();
    assert!(s.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 595 842\""));
    // Page (100, 400) turned 90° clockwise: x = y - y0 = 400, y = x - x0 = 100,
    // and the baseline now runs down the page.
    assert!(
        s.contains("<text x=\"400\" y=\"100\" font-size=\"10\" transform=\"rotate(90 400 100)\""),
        "{s}"
    );
}

#[test]
fn flate_images_and_soft_masks_become_png_in_paint_order() {
    // 2x2 RGB, Flate with a PNG predictor (rows prefixed by filter byte 0),
    // with a 2x2 gray soft mask stored raw.
    let rows: Vec<u8> = [
        vec![0u8, 255, 0, 0, 0, 255, 0],
        vec![0u8, 0, 0, 255, 255, 255, 255],
    ]
    .concat();
    let image = stream(
        "/Type/XObject/Subtype/Image/Width 2/Height 2/ColorSpace/DeviceRGB/BitsPerComponent 8\
         /Filter/FlateDecode/DecodeParms<</Predictor 15/Colors 3/Columns 2/BitsPerComponent 8>>/SMask 8 0 R",
        &deflate(&rows),
    );
    let smask = stream(
        "/Type/XObject/Subtype/Image/Width 2/Height 2/ColorSpace/DeviceGray/BitsPerComponent 8",
        &[255, 0, 128, 255],
    );
    let mut extra = fonts();
    extra.push(image);
    extra.push(smask);
    // A white box, the image over it, a black box over the image.
    let content = b"1 g 0 0 200 200 re f q 100 0 0 100 50 50 cm /Im1 Do Q 0 g 10 10 20 20 re f";
    let pdf = build_pdf(content, &extra, "/XObject<</Im1 7 0 R>>", "");
    let s = svg(&pdf, 1, &SvgOptions::default()).unwrap();
    let white = s.find("fill=\"#ffffff\"/>").unwrap();
    let mask = s.find("<mask id=\"kerani-m0\"").expect("soft mask");
    let image = s
        .find("mask=\"url(#kerani-m0)\" href=\"data:image/png;base64,iVBORw0KGgo")
        .expect("png image");
    let black = s
        .find("<path d=\"M10 10 L30 10 L30 30 L10 30 Z\"/>")
        .expect("black box");
    // The page background rect comes first; then the white box, the image and the black box in paint order.
    assert!(white < mask && mask < image && image < black, "{s}");
    assert!(s.contains("transform=\"matrix(100 0 0 100 50 50) matrix(1 0 0 -1 0 1)\""));
    // The OCR path's page_images still leaves Flate images alone.
    let doc = Document::parse_keeping_images(&pdf).unwrap();
    let mut budget = usize::MAX;
    let plain = doc.page_images(0, &mut budget).unwrap();
    assert!(plain.images[0].data.is_none() && plain.images[0].smask.is_none());
    let with = doc.page_images_with(0, &mut budget, true).unwrap();
    assert_eq!(with.images[0].format, Some("png"));
    assert_eq!(with.images[0].smask_format, Some("png"));
}

#[test]
fn images_left_out_when_asked() {
    let image = stream(
        "/Type/XObject/Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8",
        &[0],
    );
    let mut extra = fonts();
    extra.push(image);
    let pdf = build_pdf(
        b"q 10 0 0 10 0 0 cm /Im1 Do Q",
        &extra,
        "/XObject<</Im1 7 0 R>>",
        "",
    );
    let opts = SvgOptions {
        images: false,
        ..SvgOptions::default()
    };
    assert!(!svg(&pdf, 1, &opts).unwrap().contains("<image"));
    assert!(svg(&pdf, 1, &SvgOptions::default())
        .unwrap()
        .contains("<image"));
    // Out of range pages are an error, not an empty page.
    assert!(svg(&pdf, 2, &SvgOptions::default()).is_err());
    assert!(svg(&pdf, 0, &SvgOptions::default()).is_err());
}
