// SPDX-License-Identifier: GPL-3.0-only
//! How large a picture is, read from its first bytes, before anything decodes it (the same file in every Ctrl app that
//! opens pictures: ~/ctrl-tools/linux-shared/picsize.rs).
//!
//! A file of a few megabytes can say it is 60000 by 60000 pixels. Decoding takes about 14 bytes a pixel for a moment, so
//! such a picture took all the memory there was, and the app and everything else that was open ended with it. A picture
//! somebody sends you must never do that.
//!
//! And no JPEG XL picture opens at all, your own neither: the system's reader for them never comes to an end with a damaged
//! one. It kept a processor core busy until the app was closed, and a page that waited for it stood still. A drawing (SVG) of a
//! few kilobytes can be made to do the same: see [own_drawing_opens].

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The most pixels of a picture of your own (a photo library, a file you picked): cameras of "108 megapixels" and less.
#[allow(dead_code)]
pub const OWN: u64 = 110_000_000;
/// The most pixels of a picture somebody else sent, or that comes from a server: cameras of "64 megapixels" and less.
#[allow(dead_code)]
pub const SENT: u64 = 65_000_000;
/// From here only one picture at a time is decoded.
const ALONE: u64 = 40_000_000;

pub fn pixels(w: u32, h: u32) -> u64 {
    w as u64 * h as u64
}

#[allow(dead_code)]
pub fn fits(w: u32, h: u32, most: u64) -> bool {
    w > 0 && h > 0 && pixels(w, h) <= most
}

/// Whether these bytes are JPEG XL: the bare picture, or one in boxes. Told by the first bytes: the name and the type can say
/// anything.
#[allow(dead_code)]
pub fn jpeg_xl(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0x0A]) || b.starts_with(b"\0\0\0\x0CJXL ")
}

/// [jpeg_xl] for a file. (False for one that can't be read.)
#[allow(dead_code)]
pub fn file_jpeg_xl(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut b = vec![];
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && std::fs::File::open(path).is_ok_and(|f| f.take(8).read_to_end(&mut b).is_ok()) && jpeg_xl(&b)
}

/// Whether a picture may be decoded. One whose size can't be read isn't: it is damaged, or of a kind nobody sends.
/// Never a drawing (SVG) either.
#[allow(dead_code)]
pub fn opens(b: &[u8], most: u64) -> bool {
    size(b).is_some_and(|(w, h)| fits(w, h, most)) && svg(b).is_none()
}

/// [opens] for a picture somebody else sent.
#[allow(dead_code)]
pub fn sent_opens(b: &[u8]) -> bool {
    opens(b, SENT)
}

/// Whether this is a drawing (SVG) that may be opened: only where the user opens that file himself, on a page of its own. Not on
/// the main thread, and nothing may wait for it: one made for it is never done.
#[allow(dead_code)]
pub fn own_drawing_opens(b: &[u8]) -> bool {
    svg(b).is_some_and(|(w, h)| fits(w, h, OWN))
}

/// [opens] for a file.
#[allow(dead_code)]
pub fn file_opens(path: &std::path::Path, most: u64) -> bool {
    // (Never a pipe or a device: reading one could wait for ever.)
    std::fs::metadata(path).is_ok_and(|m| m.is_file()) && std::fs::File::open(path).ok().and_then(first_bytes).is_some_and(|b| opens(&b, most))
}

/// What of a file says its size.
fn first_bytes(mut f: impl std::io::Read + std::io::Seek) -> Option<Vec<u8>> {
    use std::io::{Read, SeekFrom};
    let mut b = vec![];
    f.by_ref().take(8).read_to_end(&mut b).ok()?;
    if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        // A TIFF often says it at the very end, after all its pixels: only that part, put right behind the start.
        let le = b[0] == b'I';
        f.seek(SeekFrom::Start(if le { le32(&b, 4) } else { be32(&b, 4) }? as u64)).ok()?;
        b.truncate(4);
        b.extend(if le { 8u32.to_le_bytes() } else { 8u32.to_be_bytes() });
        f.take(2 + 65535 * 12).read_to_end(&mut b).ok()?;
        return Some(b);
    }
    f.take(64 << 20).read_to_end(&mut b).ok()?;
    Some(b)
}

/// Keep what this gives while decoding: large pictures wait for each other. Not on the main thread.
#[allow(dead_code)]
pub fn turn(w: u32, h: u32) -> Option<MutexGuard<'static, ()>> {
    static ONE: Mutex<()> = Mutex::new(());
    (pixels(w, h) >= ALONE).then(|| ONE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// [turn] for the bytes of a picture.
#[allow(dead_code)]
pub fn turn_for(b: &[u8]) -> Option<MutexGuard<'static, ()>> {
    size(b).and_then(|(w, h)| turn(w, h))
}

/// Width and height as the file says: PNG, JPEG, GIF, WebP, TIFF, BMP, ICO, HEIF and AVIF, SVG. (None for JPEG XL: see above.)
pub fn size(b: &[u8]) -> Option<(u32, u32)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return (b.get(12..16)? == b"IHDR").then_some((be32(b, 16)?, be32(b, 20)?));
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        return jpeg(b);
    }
    if b.starts_with(b"GIF8") {
        return gif(b);
    }
    if b.starts_with(b"RIFF") && b.get(8..12)? == b"WEBP" {
        return webp(b);
    }
    if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        return tiff(b);
    }
    if b.starts_with(b"BM") {
        return bmp(b, 14);
    }
    if b.starts_with(&[0, 0, 1, 0]) {
        return ico(b);
    }
    if b.get(4..8) == Some(b"ftyp") {
        return heif(b);
    }
    svg(b)
}

fn be16(b: &[u8], i: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?) as u32)
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?))
}
fn le16(b: &[u8], i: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(i..i.checked_add(2)?)?.try_into().ok()?) as u32)
}
fn le32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?))
}
fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}
fn larger(a: (u32, u32), b: (u32, u32)) -> (u32, u32) {
    if pixels(b.0, b.1) > pixels(a.0, a.1) { b } else { a }
}

fn jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        // To the next marker (decoders skip what stands in between).
        while *b.get(i)? != 0xFF {
            i += 1;
        }
        while *b.get(i)? == 0xFF {
            i += 1;
        }
        let m = b[i];
        i += 1;
        match m {
            0x00 | 0x01 | 0xD0..=0xD8 => {}
            0xD9 | 0xDA => return None,
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                let (h, w) = (be16(b, i + 3)?, be16(b, i + 5)?);
                // Height 0: only said after the picture.
                return Some((w, if h == 0 { 65535 } else { h }));
            }
            _ => i += (be16(b, i)? as usize).max(2),
        }
    }
}

/// The largest of the whole and its frames (a frame can say more than the whole).
fn gif(b: &[u8]) -> Option<(u32, u32)> {
    let mut most = (le16(b, 6)?, le16(b, 8)?);
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    let mut i = 13 + table(*b.get(10)?);
    let skip = |mut i: usize| -> Option<usize> {
        loop {
            let n = *b.get(i)? as usize;
            i += 1 + n;
            if n == 0 {
                return Some(i);
            }
        }
    };
    // (Cut off: what there is.)
    while let Some(kind) = b.get(i) {
        let next = match kind {
            0x2C => {
                let (Some(w), Some(h), Some(flags)) = (le16(b, i + 5), le16(b, i + 7), b.get(i + 9)) else { break };
                most = larger(most, (w, h));
                skip(i + 10 + table(*flags) + 1)
            }
            0x21 => skip(i + 2),
            _ => None,
        };
        let Some(n) = next else { break };
        i = n;
    }
    Some(most)
}

fn webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8X" => {
            let three = |i: usize| Some(le16(b, i)? | (*b.get(i + 2)? as u32) << 16);
            Some((three(24)? + 1, three(27)? + 1))
        }
        b"VP8L" => {
            let v = le32(b, 21)?;
            Some(((v & 0x3FFF) + 1, (v >> 14 & 0x3FFF) + 1))
        }
        b"VP8 " => Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF)),
        _ => None,
    }
}

fn tiff(b: &[u8]) -> Option<(u32, u32)> {
    let le = b[0] == b'I';
    let (r16, r32) = (|i| if le { le16(b, i) } else { be16(b, i) }, |i| if le { le32(b, i) } else { be32(b, i) });
    let dir = r32(4)? as usize;
    let (mut w, mut h) = (None, None);
    for n in 0..r16(dir)? as usize {
        let e = dir.checked_add(2 + n * 12)?;
        let v = if r16(e + 2)? == 3 { r16(e + 8)? } else { r32(e + 8)? };
        match r16(e)? {
            256 => w = Some(v),
            257 => h = Some(v),
            _ => {}
        }
    }
    Some((w?, h?))
}

/// The header of a BMP at [i] (an ICO has the same, without the file's own header).
fn bmp(b: &[u8], i: usize) -> Option<(u32, u32)> {
    if le32(b, i)? == 12 {
        return Some((le16(b, i + 4)?, le16(b, i + 6)?));
    }
    Some(((le32(b, i + 4)? as i32).unsigned_abs(), (le32(b, i + 8)? as i32).unsigned_abs()))
}

fn ico(b: &[u8]) -> Option<(u32, u32)> {
    let mut most = None;
    for n in 0..le16(b, 4)? as usize {
        let at = le32(b, 6 + n * 16 + 12)? as usize;
        let one = b.get(at..)?;
        let s = if one.starts_with(b"\x89PNG") { (be32(one, 16)?, be32(one, 20)?) } else { bmp(one, 0)? };
        most = Some(most.map_or(s, |m| larger(m, s)));
    }
    most
}

/// HEIF and AVIF: the largest picture described in the file (a photo is often put together from tiles).
fn heif(b: &[u8]) -> Option<(u32, u32)> {
    let mut most = None;
    let mut i = 0;
    while let Some(n) = find(b.get(i..)?, b"ispe") {
        i += n + 4;
        if let (Some(w), Some(h)) = (be32(b, i + 4), be32(b, i + 8)) {
            most = Some(most.map_or((w, h), |m| larger(m, (w, h))));
        }
    }
    most
}

/// The size an SVG is drawn at: its width and height, or its view box.
fn svg(b: &[u8]) -> Option<(u32, u32)> {
    let s = String::from_utf8_lossy(&b[..b.len().min(64 << 10)]);
    // Only what may stand before a drawing: another kind of file, or a comment, with "<svg" somewhere in it is none.
    let mut s = s.trim_start_matches('\u{FEFF}').trim_start();
    let tag = loop {
        let end = if s.starts_with("<?") {
            s.find("?>")? + 2
        } else if s.starts_with("<!--") {
            4 + s[4..].find("-->")? + 3
        } else if s.starts_with("<!DOCTYPE") {
            let i = s.find(['>', '['])?;
            (s[i..].starts_with('>')).then_some(i + 1)?
        } else {
            let tag = s.strip_prefix("<svg")?;
            tag.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/').then_some(())?;
            break &tag[..tag.find('>')?];
        };
        s = s[end..].trim_start();
    };
    let value = |name: &str| -> Option<&str> {
        let mut from = 0;
        while let Some(i) = tag[from..].find(name) {
            let at = from + i;
            from = at + name.len();
            let rest = tag[from..].trim_start();
            if tag[..at].ends_with(|c: char| c.is_whitespace() || c == '"' || c == '\'') && rest.starts_with('=') {
                let rest = rest[1..].trim_start();
                let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                return rest[1..].split(quote).next();
            }
        }
        None
    };
    let length = |v: &str| -> Option<f64> {
        let v = v.trim();
        let end = v.find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-'))).unwrap_or(v.len());
        let unit = match v[end..].trim() {
            "" | "px" => 1.0,
            "pt" => 96.0 / 72.0,
            "pc" | "em" | "rem" => 16.0,
            "ex" | "ch" => 8.0,
            "mm" => 96.0 / 25.4,
            "cm" => 96.0 / 2.54,
            "in" => 96.0,
            _ => return None,
        };
        Some(v[..end].parse::<f64>().ok()? * unit)
    };
    let boxed: Option<(f64, f64)> = value("viewBox").and_then(|v| {
        let n: Vec<f64> = v.split(|c: char| c.is_whitespace() || c == ',').filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
        (n.len() == 4).then(|| (n[2], n[3]))
    });
    let (w, h) = (value("width"), value("height"));
    // "100%" and nothing at all: as the view box. Anything that can't be read (an entity, an exponent): not known.
    let side = |v: Option<&str>, other: Option<&str>, of: Option<f64>, per: Option<f64>| match v {
        Some(v) if !v.trim().ends_with('%') => length(v),
        // Only one of the two is there: the other follows from the shape.
        _ => match other.filter(|o| !o.trim().ends_with('%')) {
            Some(o) => Some(length(o)? * per?),
            None => of,
        },
    };
    let shape = |a: f64, b: f64| if b > 0.0 { a / b } else { f64::INFINITY };
    let (x, y) = (side(w, h, boxed.map(|b| b.0), boxed.map(|b| shape(b.0, b.1)))?, side(h, w, boxed.map(|b| b.1), boxed.map(|b| shape(b.1, b.0)))?);
    // (A float too large becomes the largest whole number.)
    (x > 0.0 && y > 0.0).then_some((x.ceil() as u32, y.ceil() as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n\0\0\0\x0DIHDR".as_slice(), &w.to_be_bytes(), &h.to_be_bytes(), &[8, 0, 0, 0, 0]].concat()
    }

    #[test]
    fn every_kind_says_its_size() {
        assert_eq!(size(&png(60000, 60000)), Some((60000, 60000)));
        // JPEG: a comment, stray bytes, a table, then the frame; the small picture inside the comment doesn't count.
        let jpeg = [&[0xFF, 0xD8, 0xFF, 0xFE, 0, 12, 0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 1, 0, 0xFF, 0xFF, 0xC4, 0, 4, 1, 2, 0xFF, 0xC2, 0, 17, 8][..], &4000u16.to_be_bytes(), &3000u16.to_be_bytes(), &[3]].concat();
        assert_eq!(size(&jpeg), Some((3000, 4000)));
        let none = [&[0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 0][..], &60000u16.to_be_bytes()].concat();
        assert_eq!(size(&none), Some((60000, 65535)));
        // GIF: 10x10 with a frame that says 50000x40000 after an extension and a frame of its own.
        let mut gif = b"GIF89a\x0A\0\x0A\0\x80\0\0AAABBB\x21\xF9\x04\0\0\0\0\0\x2C\0\0\0\0\x0A\0\x0A\0\0\x02\x01\x44\0\x2C\0\0\0\0".to_vec();
        assert_eq!(size(&gif), Some((10, 10)));
        gif.extend([50000u16.to_le_bytes(), 40000u16.to_le_bytes()].concat());
        gif.push(0);
        assert_eq!(size(&gif), Some((50000, 40000)));
        let riff = |kind: &[u8], rest: &[u8]| [b"RIFF\0\0\0\0WEBP", kind, &[0; 4], rest].concat();
        assert_eq!(size(&riff(b"VP8X", &[0, 0, 0, 0, 0xFF, 0x3F, 0, 0xFF, 0x1F, 0])), Some((16384, 8192)));
        assert_eq!(size(&riff(b"VP8L", &[0x2F, 0xFF, 0xFF, 0xFF, 0x0F])), Some((16384, 16384)));
        assert_eq!(size(&riff(b"VP8 ", &[0, 0, 0, 0x9D, 1, 0x2A, 0x80, 2, 0xE0, 1])), Some((640, 480)));
        let tiff = [&b"II*\0\x08\0\0\0\x02\0"[..], &[0, 1, 3, 0, 1, 0, 0, 0, 0x20, 3, 0, 0], &[1, 1, 4, 0, 1, 0, 0, 0, 0, 0, 1, 0]].concat();
        assert_eq!(size(&tiff), Some((800, 65536)));
        let tiff = [&b"MM\0*\0\0\0\x08\0\x02"[..], &[1, 0, 0, 3, 0, 0, 0, 1, 3, 0x20, 0, 0], &[1, 1, 0, 4, 0, 0, 0, 1, 0, 1, 0, 0]].concat();
        assert_eq!(size(&tiff), Some((800, 65536)));
        // BMP upside down, and the old header.
        let bmp = [&b"BM"[..], &[0; 12], &40u32.to_le_bytes(), &700i32.to_le_bytes(), &(-500i32).to_le_bytes()].concat();
        assert_eq!(size(&bmp), Some((700, 500)));
        let bmp = [&b"BM"[..], &[0; 12], &12u32.to_le_bytes(), &[7, 0, 5, 0]].concat();
        assert_eq!(size(&bmp), Some((7, 5)));
        let ico = [&[0u8, 0, 1, 0, 1, 0, 32, 32, 0, 0, 1, 0, 32, 0, 9, 9, 0, 0, 22, 0, 0, 0][..], &png(30000, 30000)].concat();
        assert_eq!(size(&ico), Some((30000, 30000)));
        let ispe = |w: u32, h: u32| [&b"\0\0\0\x14ispe\0\0\0\0"[..], &w.to_be_bytes(), &h.to_be_bytes()].concat();
        assert_eq!(size(&[&b"\0\0\0\x18ftypheic\0\0\0\0"[..], &ispe(512, 512), &ispe(8000, 6000), &ispe(320, 240)].concat()), Some((8000, 6000)));
    }

    #[test]
    fn jpeg_xl_never_opens() {
        let dir = std::env::temp_dir().join(format!("ctrl-jpegxl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("photo.jpg");
        for b in [&b"\xFF\x0A\x7F\0\0\0\0\0"[..], b"\xFF\x0A:5\xC8\xA7\x05\xD2N)", b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\0jxlc\xFF\x0A\x7F\0\0"] {
            assert!(jpeg_xl(b) && size(b).is_none() && !opens(b, OWN) && !sent_opens(b));
            std::fs::write(&f, b).unwrap();
            assert!(file_jpeg_xl(&f) && !file_opens(&f, OWN));
        }
        for b in [&b""[..], b"\xFF", b"\0\0\0\x0CJXL", &png(9, 9)] {
            assert!(!jpeg_xl(b));
            std::fs::write(&f, b).unwrap();
            assert!(!file_jpeg_xl(&f));
        }
        // One that isn't there, a folder, a device.
        for p in [dir.join("none.jpg"), dir.clone(), "/dev/zero".into()] {
            assert!(!file_jpeg_xl(&p) && !file_opens(&p, OWN));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_drawing_says_its_size() {
        let of = |s: &str| size(s.as_bytes());
        assert_eq!(of("<?xml version='1.0'?><!-- a --><svg xmlns='x' width=\"24\" height='48px'>"), Some((24, 48)));
        assert_eq!(of("<svg viewBox=\"0 0 512 256\" stroke-width=\"9\">"), Some((512, 256)));
        assert_eq!(of("<svg width=\"100%\" height=\"100%\" viewBox=\"0,0,40000,40000\">"), Some((40000, 40000)));
        assert_eq!(of("<svg width=\"60000\" viewBox=\"0 0 10 5\">"), Some((60000, 30000)));
        assert_eq!(of("<svg width=\"10in\" height=\"1cm\">"), Some((960, 38)));
        assert_eq!(of("<svg width=\"6e9\" height=\"6e9\">"), None);
        assert_eq!(of("<svg width=\"&a;\" height=\"1\">"), None);
        assert_eq!(of("<svg>"), None);
        assert_eq!(of("<svg width=\"99999999999999\" height=\"9\">"), Some((u32::MAX, 9)));
        // What stands before it.
        let big = "<svg width=\"60000\" height=\"60000\">";
        assert_eq!(of(&format!("\u{FEFF}\n <?xml version=\"1.0\"?>\n<?a b?><!-- <svg width=\"1\" height=\"1\"> -->\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x.dtd\"><!---->{big}")), Some((60000, 60000)));
        assert_eq!(of(&format!("<!DOCTYPE svg [<!ENTITY a \"9\">]>{big}")), None);
        for before in ["P5 9 9 255 ", "qoif", "x", "<g>", "<!ELEMENT a>", "\0"] {
            assert_eq!(of(&format!("{before}{big}")), None, "{before}");
        }
        assert_eq!(of("<svgx width=\"9\" height=\"9\">"), None);
        assert_eq!(of("<svg:svg width=\"9\" height=\"9\">"), None);
        assert_eq!(of("<svg/>"), None);
        assert_eq!(of(&format!("<!--{}-->{big}", " ".repeat(70_000))), None);
        assert_eq!(of("<!-- <svg width=\"1\" height=\"1\">"), None);
        // Only on a page of its own, also a harmless one.
        let small = b"<svg width=\"9\" height=\"9\">";
        assert!(own_drawing_opens(small) && !opens(small, OWN) && !sent_opens(small));
        assert!(!own_drawing_opens(big.as_bytes()) && !own_drawing_opens(&png(9, 9)) && !own_drawing_opens(b"\xFF\x0A:5\xC8\xA7\x05\xD2N)"));
        assert!(sent_opens(&png(8000, 6000)) && !sent_opens(&png(12000, 12000)));
    }

    #[test]
    fn nothing_that_is_damaged_or_too_large_opens() {
        // What cameras make: "50", "64", "100" and "108" megapixels are a little more than that.
        assert!(opens(&png(8192, 6144), SENT));
        assert!(opens(&png(9248, 6944), SENT));
        assert!(opens(&png(11648, 8736), OWN));
        assert!(opens(&png(12032, 9024), OWN));
        assert!(opens(&png(11000, 10000), OWN));
        assert!(!opens(&png(11001, 10000), OWN));
        assert!(!opens(&png(12000, 12000), SENT));
        assert!(opens(&png(8000, 6000), SENT));
        assert!(!opens(&png(u32::MAX, u32::MAX), OWN));
        assert!(!opens(&png(0, 5), OWN));
        assert!(!opens(b"", OWN));
        assert!(!opens(b"hello", OWN));
        // Cut off or changed anywhere: no panic.
        let gif = b"GIF89a\x0A\0\x0A\0\x80\0\0AAABBB\x21\xF9\x04\0\0\0\0\0\x2C\0\0\0\0\x0A\0\x0A\0\0\x02\x01\x44\0;";
        let tiff = b"II*\0\x08\0\0\0\xFF\xFF\0\x01\x03\0\x01\0\0\0\x20\x03\0\0";
        for b in [&png(9, 9)[..], gif, tiff, b"II*\0\xFF\xFF\xFF\xFF", b"\0\0\x01\0\xFF\xFF\0\0\0\0\0\0\0\0\0\0\0\0\xFF\xFF\xFF\xFF", b"<svg width='", b"\xFF\xD8\xFF\xE0\xFF\xFF\xFF", b"\0\0\0\x18ftypispeispe", b"\xFF\x0A\xFE\xFF\xFF", b"RIFF\0\0\0\0WEBPVP8X"] {
            for n in 0..=b.len() {
                let _ = size(&b[..n]);
                let mut c = b[..n].to_vec();
                for i in 0..n {
                    c[i] ^= 0xFF;
                    let _ = size(&c);
                    c[i] ^= 0xFF;
                }
            }
        }
    }

    #[test]
    fn a_file_says_its_size_also_at_its_end() {
        let dir = |le: bool| {
            let e = |tag: u16, v: u32| if le { [&tag.to_le_bytes()[..], &4u16.to_le_bytes(), &1u32.to_le_bytes(), &v.to_le_bytes()].concat() } else { [&tag.to_be_bytes()[..], &4u16.to_be_bytes(), &1u32.to_be_bytes(), &v.to_be_bytes()].concat() };
            [if le { vec![2, 0] } else { vec![0, 2] }, e(256, 6000), e(257, 4000), vec![0; 4]].concat()
        };
        for le in [true, false] {
            let at = 5000u32;
            let mut t = if le { [&b"II*\0"[..], &at.to_le_bytes()].concat() } else { [&b"MM\0*"[..], &at.to_be_bytes()].concat() };
            t.resize(at as usize, 7);
            t.extend(dir(le));
            assert_eq!(size(&first_bytes(std::io::Cursor::new(&t)).unwrap()), Some((6000, 4000)));
            assert_eq!(size(&t), Some((6000, 4000)));
            // Pointing past the end: not known.
            t.truncate(100);
            assert_eq!(first_bytes(std::io::Cursor::new(&t)).and_then(|b| size(&b)), None);
        }
        assert_eq!(first_bytes(std::io::Cursor::new(png(3, 4))), Some(png(3, 4)));
        assert_eq!(first_bytes(std::io::Cursor::new(b"abc")), Some(b"abc".to_vec()));
        assert!(!file_opens(std::path::Path::new("/dev/zero"), OWN));
        assert!(!file_opens(std::path::Path::new("/nonexistent"), OWN));
    }

    #[test]
    fn large_ones_wait_for_each_other() {
        assert!(turn(1000, 1000).is_none());
        let one = turn(8000, 6000);
        assert!(one.is_some());
        let other = std::thread::spawn(|| turn_for(&png(9000, 9000)).is_some());
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!other.is_finished());
        drop(one);
        assert!(other.join().unwrap());
    }
}
