//! Pixels: the frozen frame a pick shows (grim's whole desk as PPM, read
//! once), the crop a shot keeps, PNG out and in, and thumbnails.

use crate::geom::Rect;
use anyhow::{Context, Result, anyhow, bail};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// An 8-bit RGB picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Image {
    pub fn pixel(&self, x: u32, y: u32) -> Option<(u8, u8, u8)> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = ((y * self.width + x) * 3) as usize;
        Some((self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]))
    }
}

/// The whole desk the moment a pick started, with where it sits in the
/// layout: `origin` is the layout point of its top-left pixel and `scale`
/// the pixels per logical pixel (grim uses the highest monitor scale).
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub image: Image,
    pub origin: (i32, i32),
    pub scale: f64,
}

/// The width, height and header length of a binary PPM (`P6`, 8 bits),
/// what `grim -t ppm` writes.
pub fn ppm_header(bytes: &[u8]) -> Result<(u32, u32, usize)> {
    if bytes.get(..2) != Some(b"P6") {
        bail!("not a binary PPM");
    }
    let mut fields: Vec<u32> = vec![];
    let mut i = 2;
    while fields.len() < 3 {
        let c = *bytes
            .get(i)
            .ok_or_else(|| anyhow!("PPM header ends early"))?;
        if c == b'#' {
            while bytes.get(i).is_some_and(|c| *c != b'\n') {
                i += 1;
            }
        } else if c.is_ascii_digit() {
            let start = i;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            fields.push(std::str::from_utf8(&bytes[start..i])?.parse()?);
            continue;
        } else if !c.is_ascii_whitespace() {
            bail!("bad PPM header");
        }
        i += 1;
    }
    if fields[2] != 255 {
        bail!("PPM with {} levels; only 8 bits are read", fields[2]);
    }
    // One whitespace byte ends the header.
    Ok((fields[0], fields[1], i + 1))
}

/// Reads a binary PPM.
pub fn read_ppm(bytes: &[u8]) -> Result<Image> {
    let (w, h, at) = ppm_header(bytes)?;
    let len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow!("PPM too large"))?;
    let data = bytes.get(at..at + len).ok_or_else(|| {
        anyhow!(
            "PPM has {} bytes of pixels, not {len}",
            bytes.len().saturating_sub(at)
        )
    })?;
    Ok(Image {
        width: w,
        height: h,
        rgb: data.to_vec(),
    })
}

/// Reads a binary PPM header (`P6`, 8 bits) from a reader without loading
/// pixel bytes, returning `(width, height, pixel_offset)`.
fn read_ppm_header(r: &mut impl Read) -> Result<(u32, u32, u64)> {
    let mut br = BufReader::with_capacity(256, r);
    let mut pos: u64 = 0;
    let mut next = || -> Result<Option<u8>> {
        let buf = br.fill_buf()?;
        if buf.is_empty() {
            return Ok(None);
        }
        let b = buf[0];
        br.consume(1);
        pos += 1;
        Ok(Some(b))
    };
    let b0 = next()?;
    let b1 = next()?;
    if (b0, b1) != (Some(b'P'), Some(b'6')) {
        bail!("not a binary PPM");
    }
    let mut fields: Vec<u32> = vec![];
    let mut digits = Vec::with_capacity(16);
    while fields.len() < 3 {
        let c = next()?.ok_or_else(|| anyhow!("PPM header ends early"))?;
        if c == b'#' {
            while let Some(ch) = next()? {
                if ch == b'\n' {
                    break;
                }
            }
        } else if c.is_ascii_digit() {
            digits.clear();
            digits.push(c);
            loop {
                let d = next()?.ok_or_else(|| anyhow!("PPM header ends early"))?;
                if d.is_ascii_digit() {
                    digits.push(d);
                } else {
                    break;
                }
            }
            fields.push(std::str::from_utf8(&digits)?.parse()?);
        } else if !c.is_ascii_whitespace() {
            bail!("bad PPM header");
        }
    }
    if fields[2] != 255 {
        bail!("PPM with {} levels; only 8 bits are read", fields[2]);
    }
    // The single whitespace byte after maxval was already consumed by the digit loop.
    Ok((fields[0], fields[1], pos))
}

fn frame_scale(width: u32, bounds: Rect) -> f64 {
    if bounds.w > 0 {
        width as f64 / bounds.w as f64
    } else {
        1.0
    }
}

fn rect_to_pixels(width: u32, height: u32, origin: (i32, i32), scale: f64, r: &Rect) -> Rect {
    let x0 = ((r.x - origin.0) as f64 * scale).round() as i32;
    let y0 = ((r.y - origin.1) as f64 * scale).round() as i32;
    let x1 = ((r.right() - origin.0) as f64 * scale).round() as i32;
    let y1 = ((r.bottom() - origin.1) as f64 * scale).round() as i32;
    Rect::new(x0, y0, x1 - x0, y1 - y0).intersect(&Rect::new(0, 0, width as i32, height as i32))
}

/// Crops a layout rectangle straight from a binary PPM file, seeking only to
/// the needed rows. Returns the cropped image and the frame's scale.
pub fn crop_ppm_file(path: &Path, bounds: Rect, r: &Rect) -> Result<(Image, f64)> {
    let mut f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let file_len = f.metadata()?.len();
    let (width, height, at) = read_ppm_header(&mut f)?;
    let pixel_len = (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow!("PPM too large"))?;
    let end = at
        .checked_add(pixel_len)
        .ok_or_else(|| anyhow!("PPM too large"))?;
    if file_len < end {
        bail!(
            "PPM has {} bytes of pixels, not {pixel_len}",
            file_len.saturating_sub(at)
        );
    }
    let scale = frame_scale(width, bounds);
    let p = rect_to_pixels(width, height, (bounds.x, bounds.y), scale, r);
    if p.is_empty() {
        bail!("the selection is outside the captured screen");
    }
    let stride = width as u64 * 3;
    let row_bytes = p.w as usize * 3;
    let mut rgb = vec![0u8; row_bytes * p.h as usize];
    if p.w as u32 == width {
        f.seek(SeekFrom::Start(at + p.y as u64 * stride))?;
        f.read_exact(&mut rgb)?;
    } else {
        for i in 0..p.h as usize {
            let off = at + (p.y as u64 + i as u64) * stride + p.x as u64 * 3;
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut rgb[i * row_bytes..(i + 1) * row_bytes])?;
        }
    }
    Ok((
        Image {
            width: p.w as u32,
            height: p.h as u32,
            rgb,
        },
        scale,
    ))
}

/// Reads the colour of a single layout point straight from a binary PPM file.
pub fn colour_ppm_file(path: &Path, bounds: Rect, x: i32, y: i32) -> Result<Option<(u8, u8, u8)>> {
    let mut f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let file_len = f.metadata()?.len();
    let (width, height, at) = read_ppm_header(&mut f)?;
    let pixel_len = (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow!("PPM too large"))?;
    let end = at
        .checked_add(pixel_len)
        .ok_or_else(|| anyhow!("PPM too large"))?;
    if file_len < end {
        bail!(
            "PPM has {} bytes of pixels, not {pixel_len}",
            file_len.saturating_sub(at)
        );
    }
    let scale = frame_scale(width, bounds);
    let p = rect_to_pixels(
        width,
        height,
        (bounds.x, bounds.y),
        scale,
        &Rect::new(x, y, 1, 1),
    );
    if p.is_empty() {
        return Ok(None);
    }
    let off = at + (p.y as u64 * width as u64 + p.x as u64) * 3;
    f.seek(SeekFrom::Start(off))?;
    let mut px = [0u8; 3];
    f.read_exact(&mut px)?;
    Ok(Some((px[0], px[1], px[2])))
}

impl Frame {
    /// The frame for a desk whose layout spans `bounds`.
    pub fn new(image: Image, bounds: Rect) -> Frame {
        let scale = frame_scale(image.width, bounds);
        Frame {
            image,
            origin: (bounds.x, bounds.y),
            scale,
        }
    }

    /// A layout rectangle in this frame's pixels, cut to the frame.
    pub fn to_pixels(&self, r: &Rect) -> Rect {
        rect_to_pixels(
            self.image.width,
            self.image.height,
            self.origin,
            self.scale,
            r,
        )
    }

    pub fn crop(&self, r: &Rect) -> Result<Image> {
        let p = self.to_pixels(r);
        if p.is_empty() {
            bail!("the selection is outside the captured screen");
        }
        let stride = self.image.width as usize * 3;
        let mut rgb = Vec::with_capacity(p.w as usize * p.h as usize * 3);
        for row in p.y..p.bottom() {
            let start = row as usize * stride + p.x as usize * 3;
            rgb.extend_from_slice(&self.image.rgb[start..start + p.w as usize * 3]);
        }
        Ok(Image {
            width: p.w as u32,
            height: p.h as u32,
            rgb,
        })
    }

    /// The colour at a layout point.
    pub fn colour(&self, x: i32, y: i32) -> Option<(u8, u8, u8)> {
        let p = self.to_pixels(&Rect::new(x, y, 1, 1));
        if p.is_empty() {
            return None;
        }
        self.image.pixel(p.x as u32, p.y as u32)
    }
}

fn encode_png_with(img: &Image, out: impl Write, compression: png::Compression) -> Result<()> {
    let mut enc = png::Encoder::new(out, img.width, img.height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(compression);
    let mut w = enc.write_header()?;
    w.write_image_data(&img.rgb)?;
    w.finish()?;
    Ok(())
}

pub fn encode_png(img: &Image, out: impl Write) -> Result<()> {
    encode_png_with(img, out, png::Compression::Balanced)
}

fn save_png_with(img: &Image, path: &Path, compression: png::Compression) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shot.png".into());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.png.part", std::process::id()));
    let write = (|| -> Result<()> {
        let f =
            std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        encode_png_with(img, std::io::BufWriter::new(f), compression)
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// Writes a PNG beside `path` and moves it into place, so a reader never
/// sees half a file.
pub fn save_png(img: &Image, path: &Path) -> Result<()> {
    save_png_with(img, path, png::Compression::Balanced)
}

/// Writes a PNG beside `path`, re-checking `expected_mtime` immediately before
/// renaming so an external modification made during encode is never clobbered.
pub fn save_png_if_mtime(
    img: &Image,
    path: &Path,
    expected_mtime: Option<std::time::SystemTime>,
) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "shot.png".into());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{name}.{}.{seq}.png.part", std::process::id()));
    let write = (|| -> Result<()> {
        let f =
            std::fs::File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        encode_png_with(img, std::io::BufWriter::new(f), png::Compression::Balanced)
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if expected_mtime.is_some() {
        let cur_mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if cur_mtime != expected_mtime {
            let _ = std::fs::remove_file(&tmp);
            bail!("shot changed on disk since opened; close and reopen to edit");
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// Writes a cached PNG (thumbnail or pair) with fast compression.
pub fn save_cached_png(img: &Image, path: &Path) -> Result<()> {
    save_png_with(img, path, png::Compression::Fast)
}

/// Reads a PNG as RGB, dropping alpha over black: enough for thumbnails of
/// shots taken by other tools.
pub fn load_png(path: &Path) -> Result<Image> {
    load_png_over(path, [0, 0, 0])
}

/// Decodes a PNG from disk as RGB, compositing any alpha channel over `bg`.
pub fn load_png_over(path: &Path, bg: [u8; 3]) -> Result<Image> {
    let f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    decode_png(std::io::BufReader::new(f), &path.display().to_string(), bg)
}

/// Reads a PNG's `(width, height)` from its header without decoding pixels.
pub fn png_dimensions(path: &Path) -> Result<(u32, u32)> {
    let f = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let dec = png::Decoder::new(std::io::BufReader::new(f));
    let reader = dec.read_info()?;
    let info = reader.info();
    Ok((info.width, info.height))
}

/// Decodes an in-memory PNG as RGB, dropping alpha over black.
pub fn load_png_bytes(bytes: &[u8]) -> Result<Image> {
    decode_png(std::io::Cursor::new(bytes), "PNG", [0, 0, 0])
}

fn decode_png<R: BufRead + Seek>(r: R, label: &str, bg: [u8; 3]) -> Result<Image> {
    let mut dec = png::Decoder::new(r);
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow!("{label} is too large"))?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf)?;
    let len = info.buffer_size();
    let rgb = match info.color_type {
        png::ColorType::Rgb => {
            buf.truncate(len);
            buf
        }
        png::ColorType::Rgba => buf[..len]
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| {
                let a = p[3] as u16;
                let inv = 255 - a;
                [0, 1, 2].map(|i| ((p[i] as u16 * a + bg[i] as u16 * inv) / 255) as u8)
            })
            .collect(),
        png::ColorType::Grayscale => buf[..len].iter().flat_map(|g| [*g, *g, *g]).collect(),
        png::ColorType::GrayscaleAlpha => buf[..len]
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| {
                let a = p[1] as u16;
                let inv = 255 - a;
                [0, 1, 2].map(|i| ((p[0] as u16 * a + bg[i] as u16 * inv) / 255) as u8)
            })
            .collect(),
        png::ColorType::Indexed => bail!("{label}: palette left after expanding"),
    };
    Ok(Image {
        width: info.width,
        height: info.height,
        rgb,
    })
}

/// The background between and around a joined pair (bar-anchor's night).
pub const PAIR_BG: (u8, u8, u8) = (0x2e, 0x34, 0x40);
/// The gap between a joined pair, in pixels.
pub const PAIR_GAP: u32 = 16;

/// Two pictures side by side, `before` on the left, with a gap between and
/// the shorter one centred down: a before and after in one image.
pub fn side_by_side(before: &Image, after: &Image) -> Image {
    let width = before.width + PAIR_GAP + after.width;
    let height = before.height.max(after.height);
    let (r, g, b) = PAIR_BG;
    let mut rgb: Vec<u8> = std::iter::repeat_n([r, g, b], (width * height) as usize)
        .flatten()
        .collect();
    for (img, left) in [(before, 0), (after, before.width + PAIR_GAP)] {
        let top = (height - img.height) / 2;
        let row = (img.width * 3) as usize;
        for y in 0..img.height {
            let from = (y * img.width * 3) as usize;
            let to = (((top + y) * width + left) * 3) as usize;
            rgb[to..to + row].copy_from_slice(&img.rgb[from..from + row]);
        }
    }
    Image { width, height, rgb }
}

/// A smaller copy at most `max_w` by `max_h`, each pixel the average of
/// the ones it covers. Never larger than the picture.
pub fn thumbnail(img: &Image, max_w: u32, max_h: u32) -> Image {
    let s = (max_w as f64 / img.width as f64)
        .min(max_h as f64 / img.height as f64)
        .min(1.0);
    let w = ((img.width as f64 * s).round() as u32).max(1);
    let h = ((img.height as f64 * s).round() as u32).max(1);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for ty in 0..h {
        let y0 = ty * img.height / h;
        let y1 = ((ty + 1) * img.height / h).max(y0 + 1);
        for tx in 0..w {
            let x0 = tx * img.width / w;
            let x1 = ((tx + 1) * img.width / w).max(x0 + 1);
            let mut sum = [0u64; 3];
            let mut n = 0u64;
            // Every second pixel each way is plenty for a thumbnail.
            let step = if (x1 - x0) > 4 { 2 } else { 1 };
            for y in (y0..y1).step_by(step) {
                for x in (x0..x1).step_by(step) {
                    let i = ((y * img.width + x) * 3) as usize;
                    sum[0] += img.rgb[i] as u64;
                    sum[1] += img.rgb[i + 1] as u64;
                    sum[2] += img.rgb[i + 2] as u64;
                    n += 1;
                }
            }
            rgb.extend(sum.map(|v| (v / n.max(1)) as u8));
        }
    }
    Image {
        width: w,
        height: h,
        rgb,
    }
}

/// Thumbnails are at most this big: a drawer tile at twice its size.
pub const THUMB: (u32, u32) = (480, 270);

/// Where a shot's thumbnail lives.
pub fn thumb_path(id: u64) -> std::path::PathBuf {
    crate::paths::thumbs_dir().join(format!("{id}.png"))
}

/// A before and after joined side by side under cache key `key`, made when
/// missing or older than either input image.
pub fn ensure_pair_with(key: &str, before: &Path, after: &Path) -> Result<std::path::PathBuf> {
    let out = crate::paths::pairs_dir().join(format!("{key}.png"));
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(t), Some(b), Some(a)) = (modified(&out), modified(before), modified(after))
        && t >= b
        && t >= a
    {
        return Ok(out);
    }
    let joined = side_by_side(&load_png(before)?, &load_png(after)?);
    save_cached_png(&joined, &out)?;
    Ok(out)
}

/// The thumbnail for a shot, made from the shot when it is missing or
/// older than the shot (an edit wrote over it).
pub fn ensure_thumb(id: u64, shot: &Path) -> Result<std::path::PathBuf> {
    let out = thumb_path(id);
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(t), Some(s)) = (modified(&out), modified(shot))
        && t >= s
    {
        return Ok(out);
    }
    let img = load_png(shot)?;
    save_cached_png(&thumbnail(&img, THUMB.0, THUMB.1), &out)?;
    Ok(out)
}

/// The width and height a PNG says it has, from its header alone.
pub fn png_size(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut head = [0u8; 24];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_sit_side_by_side_centred() {
        let before = Image {
            width: 2,
            height: 2,
            rgb: vec![10; 12],
        };
        let after = Image {
            width: 1,
            height: 4,
            rgb: vec![200; 12],
        };
        let j = side_by_side(&before, &after);
        assert_eq!((j.width, j.height), (2 + PAIR_GAP + 1, 4));
        assert_eq!(j.pixel(0, 0), Some(PAIR_BG));
        assert_eq!(j.pixel(1, 1), Some((10, 10, 10)));
        assert_eq!(j.pixel(0, 3), Some(PAIR_BG));
        assert_eq!(j.pixel(2, 1), Some(PAIR_BG));
        assert_eq!(j.pixel(2 + PAIR_GAP, 0), Some((200, 200, 200)));
        assert_eq!(j.pixel(2 + PAIR_GAP, 3), Some((200, 200, 200)));
    }

    fn ppm(w: u32, h: u32) -> Vec<u8> {
        let mut b = format!("P6\n# grim\n{w} {h}\n255\n").into_bytes();
        for y in 0..h {
            for x in 0..w {
                b.extend([x as u8, y as u8, 7]);
            }
        }
        b
    }

    #[test]
    fn reads_grim_ppm() {
        let img = read_ppm(&ppm(4, 3)).unwrap();
        assert_eq!((img.width, img.height), (4, 3));
        assert_eq!(img.pixel(3, 2), Some((3, 2, 7)));
        assert_eq!(img.pixel(4, 0), None);
        assert!(read_ppm(b"P3\n1 1\n255\n").is_err());
        assert!(read_ppm(&ppm(4, 3)[..20]).is_err());
        let raw = ppm(5, 2);
        let (w, h, at) = ppm_header(&raw).unwrap();
        assert_eq!((w, h), (5, 2));
        assert_eq!(&raw[at..at + 3], &[0, 0, 7]);
    }

    #[test]
    fn crops_in_layout_coordinates() {
        let f = Frame::new(read_ppm(&ppm(20, 10)).unwrap(), Rect::new(-10, 0, 20, 10));
        let c = f.crop(&Rect::new(-8, 2, 3, 2)).unwrap();
        assert_eq!((c.width, c.height), (3, 2));
        assert_eq!(c.pixel(0, 0), Some((2, 2, 7)));
        assert_eq!(f.colour(0, 5), Some((10, 5, 7)));
        assert!(f.crop(&Rect::new(100, 100, 5, 5)).is_err());
        // A desk at scale 2: the frame has twice the pixels.
        let f = Frame::new(read_ppm(&ppm(40, 20)).unwrap(), Rect::new(0, 0, 20, 10));
        assert_eq!(f.scale, 2.0);
        let c = f.crop(&Rect::new(1, 1, 2, 2)).unwrap();
        assert_eq!((c.width, c.height), (4, 4));
        assert_eq!(c.pixel(0, 0), Some((2, 2, 7)));
    }

    #[test]
    fn seeking_ppm_crop_and_colour_match_in_memory() {
        let dir = std::env::temp_dir().join(format!("lineside-ppm-seek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("desk.ppm");
        std::fs::write(&path, ppm(40, 20)).unwrap();

        for bounds in [Rect::new(-10, 0, 40, 20), Rect::new(0, 0, 20, 10)] {
            let bytes = std::fs::read(&path).unwrap();
            let full = Frame::new(read_ppm(&bytes).unwrap(), bounds);
            for rect in [
                Rect::new(bounds.x, bounds.y, bounds.w, 4),
                Rect::new(bounds.x + 2, bounds.y + 3, 7, 5),
                Rect::new(bounds.x + bounds.w - 3, bounds.y + bounds.h - 2, 10, 10),
            ] {
                let (cropped, scale) = crop_ppm_file(&path, bounds, &rect).unwrap();
                assert_eq!(scale, full.scale);
                assert_eq!(cropped, full.crop(&rect).unwrap());
            }
            assert!(crop_ppm_file(&path, bounds, &Rect::new(100, 100, 5, 5)).is_err());
            assert_eq!(
                colour_ppm_file(&path, bounds, bounds.x + 3, bounds.y + 2).unwrap(),
                full.colour(bounds.x + 3, bounds.y + 2)
            );
            assert_eq!(
                colour_ppm_file(&path, bounds, bounds.x - 1, bounds.y).unwrap(),
                None
            );
        }

        let short = dir.join("short.ppm");
        std::fs::write(&short, &ppm(10, 10)[..40]).unwrap();
        assert!(crop_ppm_file(&short, Rect::new(0, 0, 10, 10), &Rect::new(0, 0, 2, 2)).is_err());
        assert!(colour_ppm_file(&short, Rect::new(0, 0, 10, 10), 0, 0).is_err());

        let bad = dir.join("bad.ppm");
        std::fs::write(&bad, b"P3\n1 1\n255\n").unwrap();
        assert!(crop_ppm_file(&bad, Rect::new(0, 0, 1, 1), &Rect::new(0, 0, 1, 1)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_round_trip_and_thumbnail() {
        let dir = std::env::temp_dir().join(format!("lineside-png-{}", std::process::id()));
        let img = read_ppm(&ppm(64, 32)).unwrap();
        let path = dir.join("a/b/shot.png");
        save_png(&img, &path).unwrap();
        assert_eq!(png_size(&path), Some((64, 32)));
        assert_eq!(load_png(&path).unwrap(), img);
        let cached = dir.join("a/b/cached.png");
        save_cached_png(&img, &cached).unwrap();
        assert_eq!(load_png(&cached).unwrap(), img);
        // Zero-copy RGB branch matches RGBA/Grayscale conversion paths.
        let rgba_path = dir.join("a/b/rgba.png");
        {
            let f = std::fs::File::create(&rgba_path).unwrap();
            let mut enc = png::Encoder::new(f, 2, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[200, 100, 50, 255, 255, 0, 0, 0])
                .unwrap();
            w.finish().unwrap();
        }
        let rgba = load_png(&rgba_path).unwrap();
        assert_eq!(rgba.pixel(0, 0), Some((200, 100, 50)));
        assert_eq!(rgba.pixel(1, 0), Some((0, 0, 0)));
        let t = thumbnail(&img, 16, 16);
        assert_eq!((t.width, t.height), (16, 8));
        let same = thumbnail(&img, 640, 640);
        assert_eq!((same.width, same.height), (64, 32));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
