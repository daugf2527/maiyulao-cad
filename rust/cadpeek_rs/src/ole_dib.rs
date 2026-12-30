//! Static OLE previews sometimes wrap a single bitmap in a GDI metafile.
//! Accept only a complete, unmirrored SRCCOPY with no other drawing commands.
//! Return a borrowed DIB for the normal raster decoder, never execute OLE/GDI.

use crate::rich_ir::raster_vpclip::MAX_RASTER_FILE_BYTES;

// Same record budget as the EMF and WMF vector interpreters.
const MAX_RECORDS: usize = 100_000;
const SRCCOPY: u32 = 0x00cc_0020;
const INFO_SIZE: usize = 40;

fn word(b: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(offset..)?.first_chunk().copied()?))
}

fn dword(b: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(offset..)?.first_chunk().copied()?))
}

fn xy32(b: &[u8], offset: usize) -> Option<(i32, i32)> {
    Some((dword(b, offset)? as i32, dword(b, offset + 4)? as i32))
}

// WMF arguments are signed and stored in reverse (Y, X) order.
fn xy16(b: &[u8], offset: usize) -> Option<(i32, i32)> {
    Some((
        word(b, offset + 2)? as i16 as i32,
        word(b, offset)? as i16 as i32,
    ))
}

fn full_dib(dib: &[u8], src: (i32, i32)) -> Option<&[u8]> {
    let (w, h) = xy32(dib, 4)?;
    let h = h.checked_abs()?;
    let bits = word(dib, 14)?;
    // Only BITMAPINFOHEADER with BI_RGB pixels and no palette.
    if dword(dib, 0)? != INFO_SIZE as u32
        || !(1..=65535).contains(&w)
        || !(1..=65535).contains(&h)
        || (w, h) != src
        || word(dib, 12)? != 1
        || !matches!(bits, 16 | 24 | 32)
        || dword(dib, 16)? != 0
        || dword(dib, 32)? != 0
    {
        return None;
    }
    let stride = (w as u64 * bits as u64).div_ceil(32) * 4;
    let bytes = stride * h as u64;
    let reported = u64::from(dword(dib, 20)?);
    // Match the raster decoder's file limit, including the BMP file header.
    if bytes + INFO_SIZE as u64 + 14 > MAX_RASTER_FILE_BYTES
        || (reported != 0 && reported != bytes)
        || dib.len() != INFO_SIZE + bytes as usize
    {
        return None;
    }
    Some(dib)
}

/// Standard WMF after optional placeable header removal.
pub(super) fn wmf(data: &[u8]) -> Option<&[u8]> {
    if !matches!(word(data, 0)?, 1 | 2) || word(data, 2)? != 9 {
        return None;
    }
    let end = (dword(data, 6)? as usize).checked_mul(2)?;
    let mut rest = data.get(18..end)?;
    let mut origin = (0, 0);
    let mut extent = None;
    let mut image = None;
    for _ in 0..MAX_RECORDS {
        let size = (dword(rest, 0)? as usize).checked_mul(2)?;
        let record = rest.get(..size)?;
        rest = rest.get(size..)?;
        match word(record, 4)? {
            0x0000 if size == 6 && rest.is_empty() => return image,
            0x0103 if size == 8 && word(record, 6)? == 8 => {} // MM_ANISOTROPIC
            0x0107 if matches!(size, 8 | 10) => {}             // SETSTRETCHBLTMODE
            0x020b if size == 10 => origin = xy16(record, 6)?,
            0x020c if size == 10 => extent = Some(xy16(record, 6)?),
            0x0b41 if image.is_none() => {
                // META_DIBSTRETCHBLT
                let dest = xy16(record, 18)?;
                // With negative window Y, a matching negative destination
                // height fills the frame upright. DIB row order is independent.
                if dword(record, 6)? != SRCCOPY
                    || xy16(record, 14)? != (0, 0)
                    || dest.0 == 0
                    || dest.1 == 0
                    || dest != extent?
                    || xy16(record, 22)? != origin
                {
                    return None;
                }
                image = Some(full_dib(record.get(26..)?, xy16(record, 10)?)?);
            }
            _ => return None,
        }
    }
    None
}

pub(super) fn emf(data: &[u8]) -> Option<&[u8]> {
    let header = dword(data, 4)? as usize;
    if dword(data, 0)? != 1
        || header < 88
        || !header.is_multiple_of(4)
        || data.get(40..44)? != b" EMF"
    {
        return None;
    }
    let mut rest = data.get(header..dword(data, 48)? as usize)?;
    let origin = xy32(data, 8)?;
    let last = xy32(data, 16)?; // inclusive rclBounds
    let end = (last.0.checked_add(1)?, last.1.checked_add(1)?);
    let size = (end.0.checked_sub(origin.0)?, end.1.checked_sub(origin.1)?);
    if size.0 <= 0 || size.1 <= 0 {
        return None;
    }
    let mut image = None;
    let mut dual = false;
    for index in 0..MAX_RECORDS {
        let len = dword(rest, 4)? as usize;
        if len < 8 || !len.is_multiple_of(4) {
            return None;
        }
        let record = rest.get(..len)?;
        rest = rest.get(len..)?;
        match dword(record, 0)? {
            14 if len >= 20 && rest.is_empty() => return image, // EMR_EOF
            33 if len == 8 => {}                                // EMR_SAVEDC
            21 | 34 | 98 if len == 12 => {}                     // stretch mode, restore, ICM mode
            70 if len >= 12 && dword(record, 8)? as usize <= len - 12 => {
                // MS-EMFPLUS §2.3.3.3: only Dual guarantees a complete EMF
                // representation independent of the EMF+ comment stream.
                let comment = record.get(12..12 + dword(record, 8)? as usize)?;
                if comment.starts_with(b"EMF+") {
                    if index == 0 {
                        dual = word(comment, 4)? == 0x4001
                            && word(comment, 6)? & 1 != 0
                            && dword(comment, 8)? == 28
                            && dword(comment, 12)? == 16
                            && comment.len() >= 32;
                    }
                    if !dual {
                        return None;
                    }
                }
            }
            30 if len == 24 && xy32(record, 8)? == origin && xy32(record, 16)? == end => {} // full clip
            76 if len >= 100 && dword(record, 40)? == 0x00aa_0029 => {} // DST no-op
            81 if image.is_none() => {
                // EMR_STRETCHDIBITS
                let info = dword(record, 48)? as usize;
                let pixels = dword(record, 56)? as usize;
                let bytes = dword(record, 60)? as usize;
                if xy32(record, 24)? != origin
                    || xy32(record, 72)? != size
                    || xy32(record, 32)? != (0, 0)
                    || dword(record, 64)? != 0 // DIB_RGB_COLORS
                    || dword(record, 68)? != SRCCOPY
                    || info < 80
                    || !info.is_multiple_of(4)
                    || dword(record, 52)? != INFO_SIZE as u32
                    || info.checked_add(INFO_SIZE)? != pixels
                {
                    return None;
                }
                let dib = record.get(info..pixels.checked_add(bytes)?)?;
                image = Some(full_dib(dib, xy32(record, 40)?)?);
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn put(b: &mut [u8], pos: usize, n: u32) {
        b[pos..pos + 4].copy_from_slice(&n.to_le_bytes());
    }

    // One pixel with DWORD-aligned storage. A zero image size is legal for BI_RGB.
    fn dib(bits: u16) -> Vec<u8> {
        let mut b = vec![0; 44];
        put(&mut b, 0, 40);
        put(&mut b, 4, 1);
        put(&mut b, 8, 1);
        put(&mut b, 12, 1 | (bits as u32) << 16);
        b[40] = 31;
        b
    }

    fn wmf_record() -> Vec<u8> {
        let mut b = vec![0; 70];
        put(&mut b, 0, 35);
        b[4..6].copy_from_slice(&0x0b41u16.to_le_bytes());
        put(&mut b, 6, SRCCOPY);
        put(&mut b, 10, 0x0001_0001);
        put(&mut b, 18, 0x0002_ffff);
        b[26..].copy_from_slice(&dib(24));
        b
    }

    pub(in crate::advanced_tables) fn make_wmf(n: usize) -> Vec<u8> {
        let mut b = vec![0; 28];
        put(&mut b, 0, 0x0009_0001);
        put(&mut b, 2, 0x0300_0009);
        put(&mut b, 18, 5);
        b[22..24].copy_from_slice(&0x020cu16.to_le_bytes());
        put(&mut b, 24, 0x0002_ffff);
        for _ in 0..n {
            b.extend_from_slice(&wmf_record());
        }
        b.extend_from_slice(&[3, 0, 0, 0, 0, 0]);
        let words = b.len() as u32 / 2;
        put(&mut b, 6, words);
        b
    }

    pub(in crate::advanced_tables) fn make_emf() -> Vec<u8> {
        let mut b = vec![0; 88 + 124 + 20];
        put(&mut b, 0, 1);
        put(&mut b, 4, 88);
        put(&mut b, 16, 1);
        b[40..44].copy_from_slice(b" EMF");
        put(&mut b, 48, 232);
        put(&mut b, 52, 3);
        let r = &mut b[88..];
        for (i, n) in [
            (0, 81),
            (4, 124),
            (16, 1),
            (40, 1),
            (44, 1),
            (48, 80),
            (52, 40),
            (56, 120),
            (60, 4),
            (68, SRCCOPY),
            (72, 2),
            (76, 1),
            (124, 14),
            (128, 20),
            (140, 20),
        ] {
            put(r, i, n);
        }
        r[80..124].copy_from_slice(&dib(16));
        b
    }

    #[test]
    fn full_frame_and_negative_window() {
        assert_eq!(wmf(&make_wmf(1)), Some(dib(24).as_slice()));
        assert_eq!(emf(&make_emf()), Some(dib(16).as_slice()));
        let mut top = dib(32);
        put(&mut top, 8, u32::MAX);
        assert_eq!(full_dib(&top, (1, 1)), Some(top.as_slice()));
    }

    #[test]
    fn dual_emf_has_a_complete_classic_stream() {
        let mut e = make_emf();
        let mut header = [0u8; 44];
        put(&mut header, 0, 70);
        put(&mut header, 4, 44);
        put(&mut header, 8, 32);
        header[12..16].copy_from_slice(b"EMF+");
        put(&mut header, 16, 0x0001_4001);
        put(&mut header, 20, 28);
        put(&mut header, 24, 16);
        e.splice(88..88, header);
        put(&mut e, 48, 276);
        put(&mut e, 52, 4);
        assert_eq!(emf(&e), Some(dib(16).as_slice()));
        put(&mut e, 104, 0x4001); // EMF+ Only
        assert!(emf(&e).is_none());
    }

    #[test]
    fn wmf_stretch_mode_with_optional_reserved_word() {
        for size in [8, 10] {
            let mut w = make_wmf(1);
            let mut record = vec![0; size];
            put(&mut record, 0, (size / 2) as u32);
            put(&mut record, 4, 0x0004_0107);
            w.splice(28..28, record);
            let words = w.len() as u32 / 2;
            put(&mut w, 6, words);
            assert_eq!(wmf(&w), Some(dib(24).as_slice()));
        }
    }

    #[test]
    fn incomplete_files_and_bad_record_sizes() {
        let w = make_wmf(1);
        let e = make_emf();
        for i in 0..w.len() {
            assert!(wmf(&w[..i]).is_none());
        }
        for i in 0..e.len() {
            assert!(emf(&e[..i]).is_none());
        }
        for n in [0, 1, 5, u32::MAX] {
            let mut broken = w.clone();
            put(&mut broken, 28, n);
            assert!(wmf(&broken).is_none());
            let mut broken = e.clone();
            put(&mut broken, 92, n);
            assert!(emf(&broken).is_none());
        }
    }

    #[test]
    fn reject_partial_or_composite_blits() {
        assert!(wmf(&make_wmf(2)).is_none());
        let mut w = make_wmf(1);
        put(&mut w, 28 + 18, 0x0002_0001);
        assert!(wmf(&w).is_none());
        for (pos, n) in [(24, 1), (32, 1), (40, 2), (68, 0), (72, 1)] {
            let mut b = make_emf();
            put(&mut b, 88 + pos, n);
            assert!(emf(&b).is_none());
        }
    }

    #[test]
    fn reject_extra_drawing_commands_and_missing_eof() {
        let mut e = make_emf();
        // Add an EMR_SETPIXELV before EOF.
        let mut record = [0u8; 20];
        put(&mut record, 0, 15);
        put(&mut record, 4, 20);
        e.splice(212..212, record);
        put(&mut e, 48, 252);
        put(&mut e, 52, 4);
        assert!(emf(&e).is_none());

        put(&mut e, 212, 70);
        put(&mut e, 220, 8);
        e[224..228].copy_from_slice(b"EMF+");
        assert!(emf(&e).is_none());

        let mut w = make_wmf(1);
        let words = (w.len() / 2 - 3) as u32;
        put(&mut w, 6, words);
        assert!(wmf(&w).is_none());
    }

    #[test]
    fn reject_bad_offsets_lengths_and_dibs() {
        for (pos, n) in [
            (48, u32::MAX),
            (52, 0),
            (56, 80),
            (60, 8),
            (60, 2),
            (64, 1),
            (88, 0x8000_0000),
            (96, 3),
            (100, 100),
            (112, 256),
        ] {
            let mut b = make_emf();
            put(&mut b, 88 + pos, n);
            assert!(emf(&b).is_none());
        }
        let mut huge = dib(32);
        put(&mut huge, 4, 65535);
        put(&mut huge, 8, 65535);
        assert!(full_dib(&huge, (65535, 65535)).is_none());
    }
}
