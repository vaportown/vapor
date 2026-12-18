// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Decode a still for a terminal thumbnail. Always check the canvas before
//! allocating pixels and take only the first frame of GIFs.

use tiny_skia::{ColorU8, Pixmap};

const DIM: u32 = 8192;
const PIXELS: usize = 16_000_000;
const BYTES: usize = PIXELS * 4;

fn canvas(w: u32, h: u32) -> Option<usize> {
    if w == 0 || h == 0 || w > DIM || h > DIM {
        return None;
    }
    let count = (w * h) as usize;
    (count <= PIXELS).then_some(count)
}

fn convert(w: u32, h: u32, data: &[u8], channels: usize) -> Option<Pixmap> {
    if data.len() != canvas(w, h)? * channels {
        return None;
    }
    let mut result = Pixmap::new(w, h)?;
    for (pixel, c) in result
        .pixels_mut()
        .iter_mut()
        .zip(data.chunks_exact(channels))
    {
        let [r, g, b, a] = match c {
            [y] => [*y, *y, *y, 255],
            [r, g, b] => [*r, *g, *b, 255],
            [r, g, b, a] => [*r, *g, *b, *a],
            _ => return None,
        };
        *pixel = ColorU8::from_rgba(r, g, b, a).premultiply();
    }
    Some(result)
}

pub(super) fn jpeg(data: &[u8], max: u32) -> Option<Pixmap> {
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    let options = DecoderOptions::default()
        .set_max_width(max as usize)
        .set_max_height(max as usize)
        .set_strict_mode(true)
        .jpeg_set_max_scans(64)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    let pixels = canvas(w, h)?;
    let channels = match decoder.output_buffer_size()? {
        len if len == pixels => 1,
        len if len == 3 * pixels => 3,
        _ => return None,
    };
    let mut rgb = vec![0; pixels * channels];
    decoder.decode_into(&mut rgb).ok()?;
    convert(w, h, &rgb, channels)
}

fn webp(data: &[u8]) -> Option<Pixmap> {
    // Simple WebP reads the dimensions from the image itself. VP8X has a
    // separate canvas and frame sizes. Keep it on the Save copy path.
    if !matches!(data.get(12..16)?, b"VP8 " | b"VP8L") {
        return None;
    }
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(data)).ok()?;
    decoder.set_memory_limit(BYTES);
    let (w, h) = decoder.dimensions();
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let mut bytes = vec![0; canvas(w, h)? * channels];
    decoder.read_image(&mut bytes).ok()?;
    convert(w, h, &bytes, channels)
}

fn gif(data: &[u8]) -> Option<Pixmap> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.set_memory_limit(gif::MemoryLimit::Bytes((BYTES as u64).try_into().ok()?));
    options.check_frame_consistency(true);
    let mut decoder = options.read_info(data).ok()?;
    let (w, h) = (u32::from(decoder.width()), u32::from(decoder.height()));
    canvas(w, h)?;
    let frame = decoder.read_next_frame().ok()??;
    let pixels = convert(frame.width.into(), frame.height.into(), &frame.buffer, 4)?;
    if pixels.width() == w && pixels.height() == h {
        return Some(pixels);
    }
    let mut result = Pixmap::new(w, h)?;
    result.draw_pixmap(
        frame.left.into(),
        frame.top.into(),
        pixels.as_ref(),
        &tiny_skia::PixmapPaint::default(),
        tiny_skia::Transform::identity(),
        None,
    );
    Some(result)
}

pub(super) fn decode(data: &[u8], expected: Option<&str>) -> Option<Pixmap> {
    let matches_type = |mime: &str| expected.is_none_or(|v| v == mime);
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && matches_type("image/png") {
        let field = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
        canvas(field(16)?, field(20)?)?;
        Pixmap::decode_png(data).ok()
    } else if data.starts_with(b"\xff\xd8\xff") && matches_type("image/jpeg") {
        jpeg(data, DIM)
    } else if data.starts_with(b"RIFF") && data.get(8..12)? == b"WEBP" && matches_type("image/webp")
    {
        webp(data)
    } else if (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"))
        && matches_type("image/gif")
    {
        gif(data)
    } else {
        None
    }
}

#[test]
fn reject_oversized_or_empty_canvases_before_allocating() {
    assert_eq!(canvas(4000, 4000), Some(PIXELS));
    for (w, h) in [
        (0, 1),
        (1, 0),
        (4001, 4000),
        (8193, 1),
        (1, 8193),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(canvas(w, h), None);
    }
    assert!(decode(b"GIF89a\xff\xff\xff\xff\x00\x00\x00", None).is_none());
}

#[test]
fn extended_webp_needs_an_independent_frame_check_before_preview() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let image = STANDARD
        .decode("UklGRhwAAABXRUJQVlA4TA8AAAAvAQAAAAcQ/Y/+ByKi/wEA")
        .unwrap();
    let mut web = b"RIFF\x2e\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\x01\0\0\0\0\0".to_vec();
    web.extend_from_slice(&image[12..]);
    assert!(decode(&image, Some("image/webp")).is_some());
    assert!(decode(&web, Some("image/webp")).is_none());
}
