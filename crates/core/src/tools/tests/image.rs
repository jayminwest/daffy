//! `core/tools.md`, "`read` of an image": magic bytes, dimensions, caps.

use serde_json::json;

use super::{Fixture, Refusing};
use crate::tools::image::{IMAGE_MAX_BYTES, dimensions, media_type};
use crate::tools::{Edit, Image, Read};

/// A PNG head: the signature and an `IHDR` chunk of `w` by `h`.
fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

fn gif(w: u16, h: u16) -> Vec<u8> {
    let mut b = b"GIF89a".to_vec();
    b.extend_from_slice(&w.to_le_bytes());
    b.extend_from_slice(&h.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0]);
    b
}

/// SOI, an APP0 segment, then SOF0 with `w` by `h`.
fn jpeg(w: u16, h: u16) -> Vec<u8> {
    let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    b.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&[0x03, 0x01, 0x22, 0x00]);
    b
}

/// A `VP8X` WebP head of `w` by `h`.
fn webp(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"RIFF\x24\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
    b.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
    b.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
    b
}

#[test]
fn magic_bytes_give_the_media_type_and_text_gives_none() {
    assert_eq!(media_type(&png(1, 1)), Some("image/png"));
    assert_eq!(media_type(&gif(1, 1)), Some("image/gif"));
    assert_eq!(media_type(b"GIF87a\x01\0\x01\0"), Some("image/gif"));
    assert_eq!(media_type(&jpeg(1, 1)), Some("image/jpeg"));
    assert_eq!(media_type(&webp(1, 1)), Some("image/webp"));
    assert_eq!(media_type(b"RIFF\0\0\0\0WAVEfmt "), None);
    assert_eq!(media_type(b"\x89PN"), None);
    assert_eq!(media_type(b"hello, world"), None);
    assert_eq!(media_type(b""), None);
}

#[test]
fn the_header_bytes_give_the_dimensions() {
    assert_eq!(dimensions("image/png", &png(640, 480)), Some((640, 480)));
    assert_eq!(dimensions("image/gif", &gif(32, 16)), Some((32, 16)));
    assert_eq!(dimensions("image/jpeg", &jpeg(1024, 768)), Some((1024, 768)));
    assert_eq!(dimensions("image/webp", &webp(300, 200)), Some((300, 200)));
    // Cut short: no dimensions, no panic.
    assert_eq!(dimensions("image/png", &png(640, 480)[..18]), None);
    assert_eq!(dimensions("image/jpeg", &[0xFF, 0xD8, 0xFF]), None);
}

#[test]
fn a_read_of_a_png_named_txt_gives_an_image_and_the_image_line() {
    let fx = Fixture::with_files(Box::new(Refusing));
    let bytes = png(640, 480);
    std::fs::write(fx.path("shot.txt"), &bytes).unwrap();
    let out = fx.run(&Read::default(), &json!({"path": "shot.txt", "offset": 5})).unwrap();
    let path = fx.path("shot.txt").canonicalize().unwrap();
    let n = bytes.len();
    assert_eq!(
        out.text,
        format!("{} · tracked\nimage image/png, {n} bytes, 640x480", path.display())
    );
    assert_eq!(out.image, Some(Image { media_type: "image/png".into(), bytes }));
    assert!(out.view.is_some());
}

#[test]
fn each_format_reads_as_its_media_type_and_a_text_file_named_png_reads_as_text() {
    let fx = Fixture::new();
    for (name, bytes, want) in [
        ("a.gif", gif(2, 2), "image/gif"),
        ("a.jpg", jpeg(2, 2), "image/jpeg"),
        ("a.webp", webp(2, 2), "image/webp"),
    ] {
        std::fs::write(fx.path(name), &bytes).unwrap();
        let out = fx.run(&Read::default(), &json!({"path": name})).unwrap();
        assert_eq!(out.image.map(|i| i.media_type), Some(want.to_owned()), "{name}");
    }
    std::fs::write(fx.path("a.png"), "not an image\n").unwrap();
    let out = fx.run(&Read::default(), &json!({"path": "a.png"})).unwrap();
    assert_eq!(out.image, None);
    assert!(out.text.ends_with("\n     1\tnot an image"), "{}", out.text);
}

#[test]
fn a_png_over_the_cap_is_an_error_that_names_the_limit() {
    let fx = Fixture::new();
    let mut big = png(10, 10);
    big.resize(usize::try_from(IMAGE_MAX_BYTES).unwrap() + 1, 0);
    std::fs::write(fx.path("big.png"), &big).unwrap();
    let err = fx.run(&Read::default(), &json!({"path": "big.png"})).unwrap_err().0;
    assert!(err.contains("is an image of 3932161 bytes. The limit is 3932160 bytes"), "{err}");

    let mut at = png(10, 10);
    at.resize(usize::try_from(IMAGE_MAX_BYTES).unwrap(), 0);
    std::fs::write(fx.path("at.png"), &at).unwrap();
    assert!(fx.run(&Read::default(), &json!({"path": "at.png"})).unwrap().image.is_some());

    std::fs::write(fx.path("wide.png"), png(9000, 10)).unwrap();
    let err = fx.run(&Read::default(), &json!({"path": "wide.png"})).unwrap_err().0;
    assert!(err.contains("is an image of 9000x10 pixels. The limit is 8000"), "{err}");
}

#[test]
fn an_edit_of_a_png_is_the_binary_error() {
    let fx = Fixture::new();
    std::fs::write(fx.path("a.png"), png(1, 1)).unwrap();
    let err =
        fx.run(&Edit::default(), &json!({"path": "a.png", "old": "a", "new": "b"})).unwrap_err();
    assert!(err.0.ends_with("is not a text file (binary)"), "{err}");
}
