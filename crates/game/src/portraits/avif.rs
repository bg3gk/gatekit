//! Self-contained 8-bit AVIF layers for the profile cache.
use image::RgbaImage;
use ravif::{BitDepth, Encoder, Img, RGBA8};
use std::io;

const SIDE: u32 = 256;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid cached portrait")
}

pub(super) fn encode(image: &RgbaImage) -> io::Result<Vec<u8>> {
    if image.dimensions() != (SIDE, SIDE) {
        return Err(invalid());
    }
    let pixels = image.pixels().map(|p| RGBA8::from(p.0)).collect::<Vec<_>>();
    let data = Encoder::new()
        .with_speed(10)
        .with_quality(88.)
        .with_alpha_quality(100.)
        .with_bit_depth(BitDepth::Eight)
        .encode_rgba(Img::new(pixels.as_slice(), SIDE as usize, SIDE as usize))
        .map_err(io::Error::other)?
        .avif_file;
    Ok(data)
}

// Only accept the small, single-image container emitted by our encoder.
fn take_box<'a>(data: &mut &'a [u8], kind: &[u8; 4]) -> io::Result<&'a [u8]> {
    let (size, rest) = data.split_first_chunk::<4>().ok_or_else(invalid)?;
    let size = (u32::from_be_bytes(*size) as usize)
        .checked_sub(4)
        .ok_or_else(invalid)?;
    let (body, next) = rest.split_at_checked(size).ok_or_else(invalid)?;
    *data = next;
    body.strip_prefix(kind).ok_or_else(invalid)
}

pub(super) fn decode(bytes: &[u8]) -> io::Result<RgbaImage> {
    if bytes.len() > 512 * 1024 {
        return Err(invalid());
    }
    let mut data = bytes;
    for kind in [b"ftyp", b"meta", b"mdat"] {
        take_box(&mut data, kind)?;
    }
    if !data.is_empty() {
        return Err(invalid());
    }
    let avif = bytes;
    // Check both AV1 headers before allocating the decoded frames.
    let items = avif_parse::read_avif(&mut &avif[..]).map_err(io::Error::other)?;
    for item in std::iter::once(&items.primary_item).chain(items.alpha_item.iter()) {
        let header =
            avif_parse::AV1Metadata::parse_av1_bitstream(item).map_err(io::Error::other)?;
        if !header.still_picture
            || header.bit_depth != 8
            || header.max_frame_width.get() != SIDE
            || header.max_frame_height.get() != SIDE
        {
            return Err(invalid());
        }
    }
    let decoded = avif_decode::Decoder::from_avif(avif)
        .and_then(|d| d.to_image())
        .map_err(io::Error::other)?;
    let mut out = RgbaImage::new(SIDE, SIDE);
    match decoded {
        avif_decode::Image::Rgba8(im)
            if (im.width(), im.height()) == (SIDE as usize, SIDE as usize) =>
        {
            for (dst, p) in out.pixels_mut().zip(im.pixels()) {
                dst.0 = [p.r, p.g, p.b, p.a];
            }
        }
        avif_decode::Image::Rgb8(im)
            if (im.width(), im.height()) == (SIDE as usize, SIDE as usize) =>
        {
            for (dst, p) in out.pixels_mut().zip(im.pixels()) {
                dst.0 = [p.r, p.g, p.b, 255];
            }
        }
        _ => return Err(invalid()),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_portraits_keep_transparency_and_reject_truncation() {
        let image = RgbaImage::from_fn(SIDE, SIDE, |x, y| {
            image::Rgba([77, 120, 240, ((x * 13) ^ (y * 7)) as u8])
        });
        let bytes = encode(&image).unwrap();
        let decoded = decode(&bytes).unwrap();
        assert!(
            image
                .pixels()
                .zip(decoded.pixels())
                .all(|(a, b)| a[3].abs_diff(b[3]) <= 4)
        );
        assert!(decode(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode(&bytes[..7]).is_err());
        assert!(encode(&RgbaImage::new(1, 1)).is_err());
    }
}
