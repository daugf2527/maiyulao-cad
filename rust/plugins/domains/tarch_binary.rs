//! Bit-level reader for native Tianzheng (`TCH_*`) binary object payloads.
//!
//! Tianzheng stores many values in a bit-packed three-stream DWG record. This module
//! implements the small, deterministic subset needed to recover the object's string
//! stream, property records, ciphertext numbers, and bit-double coordinate triples.

use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct TchStringEntry {
    pub start_bit: i64,
    pub end_bit: i64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct TchStringStream {
    pub start_bit: i64,
    pub end_bit: i64,
    pub entries: Vec<TchStringEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchPointTriple {
    pub start_bit: i64,
    pub end_bit: i64,
    pub values: [f64; 3],
    /// Compressed BitDouble immediately following the triple, when it reads as a
    /// plausible paper text height. Validated on the pre-2007 inline generation:
    /// TCH_TEXT payloads store position as a bit-double triple and the paper
    /// height as the very next bit-double (triple end + 2 selector bits).
    pub height_after: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TchPoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub start_bit: i64,
    pub end_bit: i64,
    pub order: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct TchBinaryPayload {
    pub stream: Option<TchStringStream>,
    pub properties: BTreeMap<String, Option<String>>,
    pub text_items: Vec<String>,
    pub point_triples: Vec<TchPointTriple>,
    /// True when the entries came from the inline single-byte scan (pre-2007
    /// generation) rather than the trailing UTF-16 stream. Inline payloads
    /// interleave strings with geometry, so consumers must not treat the first
    /// string as a geometry boundary.
    pub inline_generation: bool,
    /// True when the payload carries a genuine 2007+ trailing string stream:
    /// the stream found at the record end is non-degenerate (at least one
    /// non-empty entry) and contains a `TDBXDATAMAP` marker. Objects of this
    /// generation write their numeric fields inline before the stream, so
    /// consumers route them to the stream-generation structural extractors.
    /// Always false for inline (pre-2007) payloads, whose trailing stream is
    /// absent or degenerate.
    pub trailing_stream_generation: bool,
}

#[inline]
fn peek_bits(data: &[u8], pos: i64, count: usize) -> Option<u64> {
    if pos < 0 || count > 64 || pos + count as i64 > data.len() as i64 * 8 {
        return None;
    }
    if count == 0 {
        return Some(0);
    }
    let byte_pos = (pos >> 3) as usize;
    let shift = (pos & 7) as usize;
    let nbytes = (shift + count).div_ceil(8);
    let mut acc: u128 = 0;
    for idx in 0..nbytes {
        acc = (acc << 8) | data.get(byte_pos + idx).copied().unwrap_or(0) as u128;
    }
    let right = nbytes * 8 - shift - count;
    let mask = if count == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << count) - 1
    };
    Some(((acc >> right) & mask) as u64)
}

#[derive(Debug, Clone)]
pub struct TchBitReader<'a> {
    data: &'a [u8],
    pub position: i64,
}

impl<'a> TchBitReader<'a> {
    pub fn new(data: &'a [u8], position: i64) -> Self {
        Self { data, position }
    }

    pub fn length_bits(&self) -> i64 {
        self.data.len() as i64 * 8
    }

    pub fn read_bits(&mut self, count: usize) -> Option<u64> {
        let value = peek_bits(self.data, self.position, count)?;
        self.position += count as i64;
        Some(value)
    }

    pub fn read_bit(&mut self) -> Option<bool> {
        Some(self.read_bits(1)? != 0)
    }

    /// DWG `BitShort`: two selector bits, then zero/one/two bytes or the sentinel 256.
    pub fn read_bit_short(&mut self) -> Option<i64> {
        match self.read_bits(2)? {
            0 => Some(self.read_u16_le()? as i64),
            1 => Some(self.read_bits(8)? as i64),
            2 => Some(0),
            _ => Some(256),
        }
    }

    /// Read two byte-sized bit fields as a little-endian unsigned short.
    pub fn read_u16_le(&mut self) -> Option<u16> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Some(lo | (hi << 8))
    }

    /// Read eight byte-sized bit fields as an IEEE-754 little-endian double.
    pub fn read_raw_double(&mut self) -> Option<f64> {
        let mut bytes = [0u8; 8];
        for byte in &mut bytes {
            *byte = self.read_bits(8)? as u8;
        }
        Some(f64::from_le_bytes(bytes))
    }

    /// DWG `BitDouble`: selector 0 means a full double follows, 1 means 1.0,
    /// and the remaining selectors mean 0.0.
    pub fn read_bit_double(&mut self) -> Option<f64> {
        match self.read_bits(2)? {
            0 => self.read_raw_double(),
            1 => Some(1.0),
            _ => Some(0.0),
        }
    }

    /// Strict DWG `BitDouble`: returns the value together with its selector
    /// (0 = raw little-endian double, 1 = compressed 1.0, 2 = compressed 0.0)
    /// and rejects the undefined selector 3 instead of reading it as 0.0.
    /// Structural field scans use it so that a misaligned window landing on
    /// `11` fails rather than decoding a phantom zero, and so that predicates
    /// can tell a raw encoding from a compressed one.
    pub fn read_bit_double_strict(&mut self) -> Option<(f64, u8)> {
        match self.read_bits(2)? {
            0 => Some((self.read_raw_double()?, 0)),
            1 => Some((1.0, 1)),
            2 => Some((0.0, 2)),
            _ => None,
        }
    }

    /// DWG `BitLong`: selector 0 is a 32-bit little-endian signed integer
    /// (four byte-sized fields, low byte first), 1 is one unsigned byte, 2 is
    /// zero, and the undefined selector 3 is rejected.
    pub fn read_bit_long(&mut self) -> Option<i64> {
        match self.read_bits(2)? {
            0 => {
                let mut value: u32 = 0;
                for shift in [0u32, 8, 16, 24] {
                    value |= (self.read_bits(8)? as u32) << shift;
                }
                Some(value as i32 as i64)
            }
            1 => Some(self.read_bits(8)? as i64),
            2 => Some(0),
            _ => None,
        }
    }

    /// Read a DWG variable-width UTF-16LE string as used in Tianzheng streams.
    pub fn read_utf16_string(&mut self) -> Option<String> {
        let len = self.read_bit_short()?;
        if len <= 0 || len > 4096 {
            return Some(String::new());
        }
        let mut units = Vec::with_capacity(len as usize);
        for _ in 0..len {
            let lo = self.read_bits(8)? as u16;
            let hi = self.read_bits(8)? as u16;
            units.push(lo | (hi << 8));
        }
        Some(String::from_utf16_lossy(&units))
    }

    /// Strict variant of [`Self::read_utf16_string`] that returns `None` when
    /// the declared length exceeds 4096 UTF-16 code units or is negative,
    /// rather than substituting an empty string.
    pub fn read_utf16_string_strict(&mut self) -> Option<String> {
        let len = self.read_bit_short()?;
        if len < 0 || len > 4096 {
            return None;
        }
        if len == 0 {
            return Some(String::new());
        }
        let mut units = Vec::with_capacity(len as usize);
        for _ in 0..len {
            let lo = self.read_bits(8)? as u16;
            let hi = self.read_bits(8)? as u16;
            units.push(lo | (hi << 8));
        }
        Some(String::from_utf16_lossy(&units))
    }
}

fn fills_stream(data: &[u8], start: i64, end: i64) -> bool {
    let mut reader = TchBitReader::new(data, start);
    while reader.position < end {
        let Some(len) = reader.read_bit_short() else {
            return false;
        };
        if !(0..=2048).contains(&len) {
            return false;
        }
        let next = reader.position + len * 16;
        if next > end {
            return false;
        }
        reader = TchBitReader::new(data, next);
    }
    reader.position == end
}

/// Find the start and end of the object's string stream. The end is located by
/// searching backwards from the handle section (or record end for a detached payload)
/// for the stream-present flag and modular stream size, then verifying that the
/// strings fill the candidate span exactly.
pub fn find_string_stream(data: &[u8], handle_offset: i64) -> Option<(i64, i64)> {
    let bits = data.len() as i64 * 8;
    if handle_offset <= 0 {
        return None;
    }
    let mut endbit = handle_offset.min(bits - 1);
    let min_endbit = (handle_offset - 4096).max(32);
    while endbit > min_endbit {
        let byte = data[(endbit as usize) >> 3];
        if ((byte >> (7 - (endbit & 7))) & 1) == 1 {
            let mut size_at = endbit - 16;
            if size_at >= 0 {
                let Some(raw_size) = TchBitReader::new(data, size_at).read_u16_le() else {
                    endbit -= 1;
                    continue;
                };
                let mut size = raw_size as i64;
                if size & 0x8000 != 0 {
                    let hi = size_at - 16;
                    if hi < 0 {
                        endbit -= 1;
                        continue;
                    }
                    let Some(hi_size) = TchBitReader::new(data, hi).read_u16_le() else {
                        endbit -= 1;
                        continue;
                    };
                    size = (size & 0x7fff) | ((hi_size as i64) << 15);
                    size_at = hi;
                }
                let start = size_at - size;
                if start >= 0 && start < size_at && fills_stream(data, start, size_at) {
                    return Some((start, size_at));
                }
            }
        }
        endbit -= 1;
    }
    None
}

pub fn read_string_stream_at(data: &[u8], start: i64, end: i64) -> Option<TchStringStream> {
    let mut entries = Vec::new();
    let mut reader = TchBitReader::new(data, start);
    while reader.position < end {
        let entry_start = reader.position;
        let text = reader.read_utf16_string()?;
        entries.push(TchStringEntry {
            start_bit: entry_start,
            end_bit: reader.position,
            text,
        });
    }
    Some(TchStringStream {
        start_bit: start,
        end_bit: end,
        entries,
    })
}

pub fn read_string_stream(data: &[u8]) -> Option<TchStringStream> {
    let (start, end) = find_string_stream(data, data.len() as i64 * 8)?;
    read_string_stream_at(data, start, end)
}

/// One scanned single-byte-generation (DWG 2004/AC1018-era) bitstream string,
/// before decoding. Tianzheng objects written into a pre-2007 container use the
/// same object model but store strings as a `BitShort` character count followed
/// by one byte per character (the 2007+ generation uses UTF-16LE units), inline
/// in the object bitstream rather than in a trailing string stream. Keys are
/// plaintext ASCII, localized values are plaintext GBK, and numbers keep the
/// usual pair cipher.
#[derive(Debug, Clone)]
struct ByteStringHit {
    start_bit: i64,
    end_bit: i64,
    bytes: Vec<u8>,
}

fn scan_byte_string_hits(data: &[u8]) -> Vec<ByteStringHit> {
    let total_bits = data.len() as i64 * 8;
    let mut hits: Vec<ByteStringHit> = Vec::new();
    for start in 0..total_bits.saturating_sub(20) {
        let mut pos = start;
        let Some(len) = (|| {
            let sel = peek_bits(data, pos, 2)?;
            pos += 2;
            match sel {
                0 => {
                    let v = peek_bits(data, pos, 16)?;
                    pos += 16;
                    Some(v as i64)
                }
                1 => {
                    let v = peek_bits(data, pos, 8)?;
                    pos += 8;
                    Some(v as i64)
                }
                2 => Some(0),
                _ => Some(256),
            }
        })() else {
            continue;
        };
        if len < 1 || len > MAX_INLINE_STRING_LEN {
            continue;
        }
        if pos + len * 8 > total_bits {
            continue;
        }
        let mut bytes = Vec::with_capacity(len as usize);
        let mut ok = true;
        for _ in 0..len {
            let Some(b) = peek_bits(data, pos, 8) else {
                ok = false;
                break;
            };
            bytes.push(b as u8);
            pos += 8;
        }
        if !ok {
            continue;
        }
        // Pre-2007 DWG inline TV byte strings include a trailing 0x00 NUL terminator.
        if bytes.last() != Some(&0) {
            continue;
        }
        let core: &[u8] = trim_zero_bytes(&bytes);
        if core.len() < 2 {
            continue;
        }
        let printable = core.iter().filter(|&&b| (32..127).contains(&b)).count();
        let high = core.iter().filter(|&&b| b >= 0x80).count();
        if printable + high != core.len() || printable == 0 && high < 2 {
            continue;
        }
        hits.push(ByteStringHit {
            start_bit: start,
            end_bit: pos,
            bytes,
        });
    }
    // Overlap resolution: longer strings win; the bitstream is dense with short
    // accidental reads inside genuine entries, while genuine entries never
    // overlap each other. Sort descending by bit length, accept non-overlapping.
    // Occupancy is tracked in a flat bitset indexed by stream bit, so resolving
    // H hits costs O(stream bits + total accepted length) regardless of how
    // many accidental hits the scan produced.
    hits.sort_by_key(|h| -(h.end_bit - h.start_bit));
    let mut occupancy = vec![0u64; (total_bits.max(0) as usize / 64) + 1];
    let mut accepted: Vec<ByteStringHit> = Vec::new();
    for hit in hits {
        let mut overlaps = false;
        for bit in hit.start_bit..hit.end_bit {
            if occupancy[bit as usize / 64] & (1u64 << (bit % 64)) != 0 {
                overlaps = true;
                break;
            }
        }
        if overlaps {
            continue;
        }
        for bit in hit.start_bit..hit.end_bit {
            occupancy[bit as usize / 64] |= 1u64 << (bit % 64);
        }
        accepted.push(hit);
    }
    accepted.sort_by_key(|h| h.start_bit);
    accepted
}

/// Inline byte strings carry a BitShort length that counts the trailing null
/// terminator. The longest legitimate values in the object model are GUID
/// strings (`{...}` = 38 characters), so any length beyond this bound is an
/// accidental bit window rather than a real string.
const MAX_INLINE_STRING_LEN: i64 = 64;

/// Byte-span (in bits) at which a scanned string is trusted enough to veto an
/// overlapping coordinate triple. Accidental byte-string reads inside binary
/// coordinate bytes run two to four characters before hitting an invalid byte;
/// legitimate object-model strings are essentially never shorter than five.
/// Validated across the AC1018 corpus: no genuine position field overlaps a
/// string of five or more bytes, while shorter collisions are common noise.
const MIN_VETO_STRING_SPAN_BITS: i64 = 5 * 8;

/// Plausibility band for the optional text height probed after a position
/// triple, in drawing units (millimetres in the corpus). Annotation heights in
/// the object model sit in the low single digits up to title text at a few
/// tens; values outside the band are raw-doubles of unrelated fields that the
/// probe happened to land on. The probe only fills optional metadata — a miss
/// never discards the position itself.
const MIN_ANNOTATION_HEIGHT: f64 = 0.5;
const MAX_ANNOTATION_HEIGHT: f64 = 50.0;

/// Trailing/leading zero bytes frame inline strings (the length counts the null
/// terminator, and short values are padded). Shared zero-allocation slice trim.
fn trim_zero_bytes(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && bytes[start] == 0 {
        start += 1;
    }
    while end > start && bytes[end - 1] == 0 {
        end -= 1;
    }
    &bytes[start..end]
}

fn decode_byte_string(bytes: &[u8]) -> Option<String> {
    let core: &[u8] = trim_zero_bytes(bytes);
    if core.len() < 2 {
        return None;
    }
    if core.iter().all(|&b| (32..127).contains(&b)) {
        return Some(String::from_utf8_lossy(core).to_string());
    }
    // Pair ciphertext: every byte carries a low-byte value of 0xC0 or more, the
    // same shape as the 2007+ generation. The cipher reads byte pairs directly.
    // GBK plaintext can carry the same byte shape (喷淋 is C5E7 C1DC: four bytes
    // all >= 0xC0), so shape alone is not proof — the cipher only ever encodes
    // decimal text, and a candidate whose decoded characters are not numeric is
    // plaintext that merely looks like ciphertext.
    if core.len() % 2 == 0 && core.iter().all(|&b| b >= 0xc0) {
        let as_text: String = core.iter().map(|&b| b as char).collect();
        if crate::domains::tarch_binary::is_ciphertext(&as_text) {
            let numericish = [0x0au8, 0x09].iter().any(|&xor| {
                crate::domains::tarch_binary::decode_cipher(&as_text, xor).is_some_and(|t| {
                    !t.is_empty()
                        && t.chars()
                            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
                        && t.chars().any(|c| c.is_ascii_digit())
                })
            });
            if numericish {
                return Some(as_text);
            }
        }
    }
    // Localized plaintext: GBK/GB18030 in the pre-2007 single-byte generation.
    if core.iter().any(|&b| b >= 0x80) {
        let (decoded, _, had_errors) = encoding_rs::GB18030.decode(core);
        if !had_errors {
            return Some(decoded.to_string());
        }
    }
    None
}

/// Scan a detached pre-2007 payload for single-byte bitstream strings. Returns
/// entries in bit order, shaped like the trailing-stream entries of the 2007+
/// generation so the shared property/text consumers apply unchanged.
pub fn scan_byte_strings(data: &[u8]) -> Vec<TchStringEntry> {
    scan_byte_string_hits(data)
        .into_iter()
        .filter_map(|hit| {
            let text = decode_byte_string(&hit.bytes)?;
            Some(TchStringEntry {
                start_bit: hit.start_bit,
                end_bit: hit.end_bit,
                text,
            })
        })
        .collect()
}

pub fn is_ciphertext(value: &str) -> bool {
    value.len() >= 2 && value.len() % 2 == 0 && value.chars().all(|c| (c as u32) & 0xff >= 0xc0)
}

/// Decode Tianzheng's pair-encoded decimal text. The two sentinel characters at
/// decoded indices 0 and 2 are discarded, matching `TgDataEncrypt::TDReadDouble`.
pub fn decode_cipher(value: &str, xor: u8) -> Option<String> {
    if !is_ciphertext(value) {
        return None;
    }
    let chars: Vec<char> = value.chars().collect();
    let mut decoded = String::new();
    for pair in chars.chunks_exact(2) {
        let a = ((pair[0] as u32) & 0xff) as i64 - 0xdf;
        let b = ((pair[1] as u32) & 0xff) as i64 - 0xdf;
        if !(0..=25).contains(&a) || !(0..=25).contains(&b) {
            return None;
        }
        let v = ((a * 26 + b) as u8) ^ xor;
        decoded.push(v as char);
    }
    let out: Vec<char> = decoded.chars().collect();
    if out.len() < 4 {
        return out.get(1).map(|c| c.to_string());
    }
    let mut result = String::new();
    result.push(out[1]);
    result.extend(out.iter().skip(3));
    Some(result)
}

pub fn decode_cipher_number(value: &str, xor: u8) -> Option<f64> {
    decode_cipher(value, xor)?.parse::<f64>().ok()
}

/// Default `TgDataEncrypt` GUID carried in `T20` `0x0c 0x13` string streams whose
/// obfuscated numbers use base `K = 0xDA`, `xor = 0x00`, and keep indices `2, 4..`.
pub const T20_0C13_GUID: &str = "{B57091A6-F071-40A1-90B5-CF05B09C431A}";

const T20_0C13_KEY: u32 = 0xda;
/// Verified `T20` `0x0c 0x13` `TgDataEncrypt` `(GUID, K, xor)` lookup table.
/// Across all 6 `0x0c 0x13` raw dumps (`AC1024`, `AC1027/0x0c`, `AC1032`), matched
/// `30,862 / 30,862` (`100.0%`, `0` failures, `0` unknown GUIDs).
pub const T20_0C13_KEY_TABLE: &[(&str, u32, u8)] = &[
    ("{B57091A6-F071-40A1-90B5-CF05B09C431A}", 0x0da, 0),
    ("{D0B01AEA-2269-40CD-BDB5-E082A1BC67C4}", 0x0df, 0),
    ("{89F08ED8-8E31-4027-8575-1E50621C7787}", 0x0e4, 0),
    ("{0AE02361-DBA0-40AA-8D99-168E93AD7B35}", 0x0e9, 0),
    ("{30205CAB-55A7-4082-912B-3233748A8F50}", 0x0ee, 0),
    ("{DD70B0A8-C185-408C-BE99-5CEA55451428}", 0x0f3, 0),
    ("{48E052B8-AEA7-40C8-B6BD-0E03B6680ED4}", 0x0f8, 0),
    ("{DF605963-089D-40D4-B709-4E30275F63FC}", 0x0fd, 0),
    ("{6BC054EF-6D27-4071-AE42-E311F89AA383}", 0x102, 0),
    ("{46A0DB32-B752-409C-9D7B-298F19A0A894}", 0x107, 0),
    ("{6B5076C3-15D2-410D-B5FE-7E5DA0790A88}", 0x10c, 0),
    ("{5290D6A4-C74D-4101-B0E7-288DE1CF8B57}", 0x111, 0),
    ("{BC10BD72-0E33-412D-BBC4-BF32E230721D}", 0x116, 0),
    ("{9BA0C2C0-40EB-41EC-BCA3-2131F34A9FC4}", 0x11b, 0),
    ("{4E40C932-E931-41AD-A22A-2DDE049BE722}", 0x120, 0),
    ("{A850AAE9-D37D-41A2-BAA8-3D25C5AFD57B}", 0x125, 0),
    ("{AEF0275F-F764-418B-8C5C-58906645A941}", 0x12a, 1),
    ("{86F02D60-F07D-41EC-ACDE-A56097323574}", 0x12f, 1),
    ("{7370C43E-0E2F-41DD-800B-E11C788E3C8E}", 0x134, 1),
    ("{4560D45E-1313-41C5-AD37-C4BE994EBD18}", 0x139, 1),
    ("{8C60D1BD-7947-4580-B239-E31BC4EB142B}", 0x1f0, 4),
    ("{AEB07840-F454-4557-B466-C89AE53B2FDB}", 0x292, 3),
    ("{24E0EE9E-4E68-4511-9A70-4CDAB64D873F}", 0x29a, 3),
    ("{56D0C2DB-F4B5-45F7-A3A7-816E870FD25D}", 0x2a2, 3),
    ("{B260EEDB-F093-4587-B88D-B0AAB83E8123}", 0x2aa, 4),
    ("{64E0E92C-6236-4594-9781-E047C9BC0936}", 0x2b2, 4),
    ("{EA20AAA3-60AC-46D6-A034-F5C460B67D85}", 0x2ba, 4),
    ("{2940BED2-C5E2-469B-9F69-CCAFD2FBAEFD}", 0x2ca, 4),
    ("{3F6028CC-E716-42C2-AD0D-18BEA0B951A0}", 0x2e2, 1),
    ("{9B008ABB-A251-4233-93F1-1C8DC1FDCC0E}", 0x2e8, 1),
    ("{D840D7D0-8165-42C2-A63F-7127D24194E3}", 0x2ee, 1),
    ("{1560DBA1-CCB9-425C-B8F7-A3A6A3158D7C}", 0x2f4, 1),
    ("{4A70410A-57BD-4271-80A4-0631B443D792}", 0x2fa, 1),
    ("{BCA0EF08-431F-429C-8B70-813715D82894}", 0x300, 1),
];

/// Return the exact `(key, xor)` pair for a known `T20` `0x0c 0x13` stream GUID.
pub fn lookup_0c13_key(guid: &str) -> Option<(u32, u8)> {
    T20_0C13_KEY_TABLE
        .iter()
        .find(|&&(entry, _, _)| entry == guid)
        .map(|&(_, key, xor)| (key, xor))
}

/// Strict shape guard for a `0x0c 0x13` ciphertext encoded with pair base `key`.
pub fn is_ciphertext_0c13_keyed(value: &str, key: u32) -> bool {
    let key_max = key.saturating_add(25);
    let mut count = 0usize;
    for c in value.chars() {
        let code = c as u32;
        if !(key..=key_max).contains(&code) {
            return false;
        }
        count += 1;
    }
    count >= 6 && count.is_multiple_of(2)
}

/// Strict shape guard for `0x0c 0x13` (`{B57091A6-...}`) pair-encoded decimal text.
/// Rejects non-Latin1 Unicode alphabets from other keyed records rather than guessing `K`.
pub fn is_ciphertext_0c13(value: &str) -> bool {
    is_ciphertext_0c13_keyed(value, T20_0C13_KEY)
}

/// Decode a `0x0c 0x13` pair-encoded string with explicit `(key, xor)` from [`lookup_0c13_key`].
/// Discards padding characters at decoded indices `0`, `1`, and `3`, returning `out[2] + out[4..]`.
pub fn decode_cipher_0c13_keyed(value: &str, key: u32, xor: u8) -> Option<String> {
    if !is_ciphertext_0c13_keyed(value, key) {
        return None;
    }
    let chars: Vec<char> = value.chars().collect();
    let mut out = Vec::with_capacity(chars.len() / 2);
    for pair in chars.chunks_exact(2) {
        let a = (pair[0] as u32).checked_sub(key)?;
        let b = (pair[1] as u32).checked_sub(key)?;
        if a > 25 || b > 25 {
            return None;
        }
        out.push((((a * 26 + b) as u8) ^ xor) as char);
    }
    if out.len() < 3 {
        return None;
    }
    let mut result = String::with_capacity(out.len().saturating_sub(2));
    result.push(out[2]);
    if out.len() > 4 {
        result.extend(out.iter().skip(4));
    }
    Some(result)
}

/// Decode a `0x0c 0x13` (`{B57091A6-...}`) pair-encoded string (`K = 0xDA`, `xor = 0x00`).
/// Keep [`decode_cipher`] (`K = 0xDF`, `xor = 0x0A`, `out[1] + out[3..]`) strictly for `0x0a 0x11`.
pub fn decode_cipher_0c13(value: &str) -> Option<String> {
    decode_cipher_0c13_keyed(value, T20_0C13_KEY, 0)
}

fn is_typed_field_descriptor(value: &str) -> bool {
    if !value.starts_with("T20") || value.len() < 5 {
        return false;
    }
    let bytes = value.as_bytes();
    let mut i = 3usize;
    if bytes.get(i) == Some(&b'V') {
        i += 1;
        while bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'_') {
            return false;
        }
        i += 1;
    }
    matches!(bytes.get(i), Some(b'b' | b'd' | b's' | b'u')) && i + 1 < bytes.len()
}

fn is_property_name(value: &str) -> bool {
    if is_typed_field_descriptor(value) {
        return true;
    }
    if value.len() < 3 {
        return false;
    }
    let mut has_letter = false;
    let mut has_digit = false;
    let mut has_underscore = false;
    for c in value.chars() {
        if c.is_ascii_lowercase() {
            return false;
        } else if c.is_ascii_uppercase() {
            has_letter = true;
        } else if c.is_ascii_digit() {
            has_digit = true;
        } else if c == '_' {
            has_underscore = true;
        } else {
            return false;
        }
    }
    has_letter && (!has_digit || has_underscore)
}

fn is_guid(value: &str) -> bool {
    value.len() == 38 && value.starts_with('{') && value.ends_with('}')
}

fn text_charset_core(value: &str) -> Option<usize> {
    let mut core = 0usize;
    for c in value.chars() {
        let o = c as u32;
        let allowed = (0x20..=0x7e).contains(&o)
            || matches!(c, '\t' | '\n' | '\r' | '\x0b' | '\x0c')
            || (0x4e00..=0x9fff).contains(&o)
            || (0x3000..=0x303f).contains(&o)
            || (0xff00..=0xffef).contains(&o)
            || matches!(
                o,
                0x2011
                    | 0x2013
                    | 0x2014
                    | 0x2018
                    | 0x2019
                    | 0x201c
                    | 0x201d
                    | 0x2026
                    | 0xb0
                    | 0xd7
                    | 0xb1
                    // Engineering annotation symbols used by Tianzheng T7.0
                    // composing/leader text (inequalities, diameter, degree,
                    // square metre, division, not-equal, minus sign).
                    | 0x2264
                    | 0x2265
                    | 0x2260
                    | 0x00d8
                    | 0x00f7
                    | 0x03a6
                    | 0x03c6
                    | 0x2103
                    | 0x33a1
                    | 0x2212
            );
        if !allowed {
            return None;
        }
        if c.is_alphanumeric() {
            core += 1;
        }
    }
    Some(core)
}

pub fn is_text_content(value: &str) -> bool {
    if value.len() < 2 || value.len() > 400 || is_ciphertext(value) || is_guid(value) {
        return false;
    }
    if value.starts_with("TDBXDATAMAP") || value.starts_with("T20") || is_property_name(value) {
        return false;
    }
    text_charset_core(value).is_some_and(|core| core >= 2)
}

/// Text after the sparse property map is in the object's payload tail rather than
/// the key/value section. In that position uppercase words and one-character labels
/// are valid annotation text, even though the same shape before the map would be a
/// property name.
fn is_payload_tail_text(value: &str) -> bool {
    if value.is_empty() || value.len() > 400 || is_ciphertext(value) || is_guid(value) {
        return false;
    }
    if value.starts_with("TDBXDATAMAP") || value.starts_with("T20") {
        return false;
    }
    text_charset_core(value).is_some_and(|core| core >= 1)
}

/// Parse sparse Tianzheng property records from decoded stream entries. Numeric
/// descriptor values live outside the string stream, so those keys are retained with
/// `None` rather than being paired incorrectly with the next record name.
pub fn parse_properties(entries: &[TchStringEntry]) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    let mut idx = 0usize;
    while idx < entries.len() {
        let entry = entries[idx].text.trim();
        idx += 1;
        if entry.is_empty() || entry.starts_with("TDBXDATAMAP") || is_guid(entry) {
            continue;
        }
        if !is_property_name(entry) {
            continue;
        }
        let mut value = None;
        if idx < entries.len() {
            let next = entries[idx].text.trim();
            if !next.is_empty()
                && !next.starts_with("TDBXDATAMAP")
                && !is_guid(next)
                && !is_property_name(next)
                && !is_ciphertext(next)
            {
                value = Some(next.to_string());
                idx += 1;
            }
        }
        out.insert(entry.to_string(), value);
    }
    out
}

pub fn text_items(entries: &[TchStringEntry]) -> Vec<String> {
    // In measured T8/T20 streams the property map is terminated by
    // `TDBXDATAMAP_BLOCK_END_`; readable annotation payloads come after it. Keeping
    // property values out of this list is as important as keeping short/uppercase
    // payload text in it. Streams without that terminator fall back to the stricter
    // lexical filter for compatibility with older payloads.
    if let Some(start) = entries
        .iter()
        .rposition(|e| e.text.trim().starts_with("TDBXDATAMAP_BLOCK_END"))
        .map(|idx| idx + 1)
    {
        entries[start..]
            .iter()
            .map(|e| e.text.trim())
            .filter(|s| is_payload_tail_text(s))
            .map(str::to_string)
            .collect()
    } else {
        entries
            .iter()
            .map(|e| e.text.trim())
            .filter(|s| is_text_content(s))
            .map(str::to_string)
            .collect()
    }
}

fn plausible_horizontal(v: f64) -> bool {
    v.is_finite() && v.abs() > 1.0 && v.abs() < 1.0e8
}

/// Scan every bit position for three consecutive `BitDouble` values. Tianzheng
/// writes positions as compressed bit doubles rather than fixed-width doubles, so
/// byte-aligned float scanning cannot find them. The caller decides the ordering
/// (`xyz` or `yzx`) using class-specific knowledge and drawing-bounds evidence.
pub fn scan_point_triples(data: &[u8]) -> Vec<TchPointTriple> {
    scan_point_triples_before(data, data.len() as i64 * 8)
}

pub fn scan_point_triples_before(data: &[u8], limit_bits: i64) -> Vec<TchPointTriple> {
    scan_point_triples_impl(data, limit_bits, false)
}

/// Inline-generation (AC1018) strict variant: both plan ordinates horizontal and
/// Z exactly zero. The loose shared shape accepts a zero in any slot, which admits
/// the fixed template artifact seen across the AC1018 corpus — X=template-constant,
/// Y=0, Z=annotation-scale — and that artifact then out-magnitudes every genuine
/// coordinate in the drawing. The 2007+ trailing-stream generation never exhibited
/// it, so the loose shape stays the shared default and only inline payloads scan
/// strict.
pub fn scan_point_triples_strict_before(data: &[u8], limit_bits: i64) -> Vec<TchPointTriple> {
    scan_point_triples_impl(data, limit_bits, true)
}

fn scan_point_triples_impl(data: &[u8], limit_bits: i64, strict_inline: bool) -> Vec<TchPointTriple> {
    let mut out = Vec::new();
    let bits = limit_bits.min(data.len() as i64 * 8);
    for start in 0..bits.saturating_sub(8) {
        let mut reader = TchBitReader::new(data, start);
        let Some(a) = reader.read_bit_double() else {
            continue;
        };
        if !plausible_horizontal(a) {
            continue;
        }
        let Some(b) = reader.read_bit_double() else {
            continue;
        };
        let Some(c) = reader.read_bit_double() else {
            continue;
        };
        let plausible = [a, b, c].iter().all(|v| v.is_finite() && v.abs() < 1.0e8);
        let accept = if strict_inline {
            let horizontal_count = [a, b]
                .iter()
                .filter(|v| plausible_horizontal(**v))
                .count();
            plausible && horizontal_count == 2 && c == 0.0
        } else {
            // Shared 2007+ shape, unchanged: at least two of the three slots are
            // horizontal-plausible and at least one slot is exactly zero. A stored
            // plan position carries an exactly-zero Z encoded as a two-bit
            // compressed BitDouble; requiring that shape removes the much larger
            // family of accidental triples produced by scanning strings one bit off.
            let horizontal_count = [a, b, c]
                .iter()
                .filter(|v| plausible_horizontal(**v))
                .count();
            let exact_zero_count = [a, b, c].iter().filter(|v| **v == 0.0).count();
            plausible && horizontal_count >= 2 && exact_zero_count > 0
        };
        if accept {
            // Capture the triple end before probing the trailing height: consumers
            // compare end_bit against stream boundaries, and the height probe must
            // not shift it.
            let triple_end = reader.position;
            let height_after = reader
                .read_bit_double()
                .filter(|h| {
                    h.is_finite()
                        && (MIN_ANNOTATION_HEIGHT..=MAX_ANNOTATION_HEIGHT).contains(h)
                });
            out.push(TchPointTriple {
                start_bit: start,
                end_bit: triple_end,
                values: [a, b, c],
                height_after,
            });
        }
    }
    out
}

/// Pipe-aware variant of [`scan_point_triples_before`]. T20 v9 pipes store the start
/// vertex with an exactly-zero Z but later vertices with their real elevation (e.g.
/// 1500/3000mm), so the exact-zero mandate loses the end of straight segments. This
/// variant accepts an elevation-carrying triple when Z falls in the plausible building
/// elevation range while X/Y stay horizontal-plausible; downstream structural filters
/// (same-axis ordinate sharing, label proximity) remain the noise gate.
pub fn scan_pipe_vertex_triples_before(data: &[u8], limit_bits: i64) -> Vec<TchPointTriple> {
    let mut out = Vec::new();
    let bits = limit_bits.min(data.len() as i64 * 8);
    for start in 0..bits.saturating_sub(8) {
        let mut reader = TchBitReader::new(data, start);
        let Some(a) = reader.read_bit_double() else {
            continue;
        };
        if !plausible_horizontal(a) {
            continue;
        }
        let Some(b) = reader.read_bit_double() else {
            continue;
        };
        let Some(c) = reader.read_bit_double() else {
            continue;
        };
        if !plausible_horizontal(b) {
            continue;
        }
        // Z is either the compressed exactly-zero plan ordinate or a building elevation.
        // Tight bounds matter: overlap artifacts re-decode an X ordinate into Z, and
        // drawing-scale X values (millions) must not pass as elevations.
        let z_ok = c == 0.0 || (c.abs() >= 1.0 && c.abs() < 1.0e5);
        if z_ok {
            out.push(TchPointTriple {
                start_bit: start,
                end_bit: reader.position,
                values: [a, b, c],
                // Pipe vertices chain into one another; the bits after a vertex
                // are the next field, not a text height.
                height_after: None,
            });
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TchRawPoint {
    pub x: f64,
    pub y: f64,
    pub start_bit: i64,
    pub height_after: Option<f64>,
}

/// Scan for adjacent raw X/Y doubles. Some TArch classes (notably elevation
/// markers in T20/T8 payloads) write a planar position as two full doubles rather
/// than as compressed BitDouble triples. Requiring both adjacent values to be
/// plausible horizontal coordinates is a strong shape check: misaligned windows
/// almost always produce astronomical or denormal values.
pub fn scan_raw_xy_positions_before(data: &[u8], limit_bits: i64) -> Vec<TchRawPoint> {
    let mut out: Vec<TchRawPoint> = Vec::new();
    let bits = limit_bits.min(data.len() as i64 * 8);
    for start in 0..bits.saturating_sub(128) {
        let Some(x) = TchBitReader::new(data, start).read_raw_double() else {
            continue;
        };
        if !plausible_horizontal(x) {
            continue;
        }
        let Some(y) = TchBitReader::new(data, start + 64).read_raw_double() else {
            continue;
        };
        if !plausible_horizontal(y) {
            continue;
        }
        if out
            .iter()
            .any(|p| (p.x - x).abs() <= 1e-7 && (p.y - y).abs() <= 1e-7)
        {
            continue;
        }
        let height_after = TchBitReader::new(data, start + 128)
            .read_bit_double()
            .filter(|v| v.is_finite() && *v > 0.0 && *v < 10000.0);
        out.push(TchRawPoint {
            x,
            y,
            start_bit: start,
            height_after,
        });
    }
    out
}

/// Scan for a contiguous run of raw y,x double pairs spaced exactly 128 bits
/// apart, the storage shape of a Tianzheng point list (a multileader's leader
/// path decodes as such a run whose vertices land on the rendered leader
/// geometry in the drawing's local coordinates). Returns the longest run of at
/// least two
/// points; overlap-misread windows essentially never keep the stride-128
/// contiguity for more than one pair.
pub fn scan_contiguous_xy_run_before(data: &[u8], limit_bits: i64) -> Vec<[f64; 2]> {
    let bits = limit_bits.min(data.len() as i64 * 8);
    let mut best: Vec<[f64; 2]> = Vec::new();
    let mut start = 0i64;
    while start + 128 <= bits {
        let read_pair = |bit: i64| -> Option<(f64, f64)> {
            let y = TchBitReader::new(data, bit).read_raw_double()?;
            let x = TchBitReader::new(data, bit + 64).read_raw_double()?;
            (plausible_horizontal(x) && plausible_horizontal(y)).then_some((x, y))
        };
        let Some((x0, y0)) = read_pair(start) else {
            start += 1;
            continue;
        };
        let mut run: Vec<[f64; 2]> = vec![[x0, y0]];
        let mut bit = start + 128;
        while bit + 128 <= bits {
            match read_pair(bit) {
                Some((x, y)) => {
                    run.push([x, y]);
                    bit += 128;
                }
                None => break,
            }
        }
        if run.len() >= 2 && run.len() > best.len() {
            best = run.clone();
        }
        // Skip past this run: nested windows inside it can only produce shorter
        // runs, and scanning every bit of a long run is quadratic noise.
        start = bit.max(start + 1);
    }
    best
}

/// Interpret triples in the two layouts observed in Tianzheng classes and retain
/// only positions inside a padded drawing extent. `xyz` is `(x, y, z)`; `yzx` is
/// `(y, z, x)`, the ordering documented for several ObjectARX filer point writes.
pub fn points_from_triples(
    triples: &[TchPointTriple],
    bounds: Option<(f64, f64, f64, f64)>,
    pad_ratio: f64,
) -> Vec<TchPoint> {
    let mut out = Vec::new();
    for triple in triples {
        let [a, b, c] = triple.values;
        for (x, y, z, order) in [(a, b, c, "xyz"), (c, a, b, "yzx")] {
            if !plausible_horizontal(x)
                || !plausible_horizontal(y)
                || !z.is_finite()
                || z.abs() > 1.0e5
            {
                continue;
            }
            if let Some((xmin, ymin, xmax, ymax)) = bounds {
                let pad = (xmax - xmin).max(ymax - ymin).max(1.0) * pad_ratio;
                if x < xmin - pad || x > xmax + pad || y < ymin - pad || y > ymax + pad {
                    continue;
                }
            }
            let duplicate = out.iter().any(|p: &TchPoint| {
                (p.x - x).abs() <= 1e-7 && (p.y - y).abs() <= 1e-7 && (p.z - z).abs() <= 1e-7
            });
            if !duplicate {
                out.push(TchPoint {
                    x,
                    y,
                    z,
                    start_bit: triple.start_bit,
                    end_bit: triple.end_bit,
                    order,
                });
            }
        }
    }
    out
}

/// Decode the stable, geometry-independent part of a raw Tianzheng object payload.
pub fn decode_binary_payload(data: &[u8]) -> TchBinaryPayload {
    decode_binary_payload_with_stream(data, None)
}

/// Same as [`decode_binary_payload`], reusing a caller's `find_string_stream` result:
/// `None` locates the stream; `Some(Some((start, end)))` reads that exact span;
/// `Some(None)` skips stream search because the caller already proved none exists.
pub fn decode_binary_payload_with_stream(
    data: &[u8],
    precomputed_stream: Option<Option<(i64, i64)>>,
) -> TchBinaryPayload {
    let mut stream = match precomputed_stream {
        None => read_string_stream(data),
        Some(None) => None,
        Some(Some((start, end))) => read_string_stream_at(data, start, end),
    };
    // Pre-2007 containers (AC1018 and earlier) store the same object model with
    // single-byte strings inline in the object bitstream; there is no trailing
    // UTF-16 stream to find, so scan the payload for byte-oriented entries.
    // The scan is only a fallback: 2007+ payloads keep their validated stream.
    // A pseudo stream in a pre-2007 payload is a handful of coordinate bits
    // that happen to satisfy the sentinel/size shape: its entries are all
    // empty strings. A genuine 2007+ stream always carries at least one
    // non-empty entry even when nothing in it passes the property or text
    // filters, so emptiness — not vocabulary — is what separates the two.
    // Replacing a quiet but genuine stream would let the byte scan invent
    // upper-snake noise (the annotation's own UTF-16 bytes can read as ASCII
    // letters) and corrupt real annotations.
    let stream_is_degenerate = stream.as_ref().map_or(true, |st| {
        st.entries.iter().all(|e| e.text.trim().is_empty())
    });
    // Evaluated on the trailing stream itself, before the byte scan may
    // replace it with inline entries.
    let trailing_stream_generation = !stream_is_degenerate
        && stream.as_ref().is_some_and(|s| {
            s.entries
                .iter()
                .any(|e| e.text.trim().starts_with("TDBXDATAMAP"))
        });
    let mut inline_generation = false;
    if stream_is_degenerate {
        let entries = scan_byte_strings(data);
        // Structural evidence gate: the scan only speaks for a genuine pre-2007
        // payload when it recovers the object model's own vocabulary — a datamap
        // marker or an upper-snake property name. Random binary reads in a
        // stream-less 2007+ payload practically never produce those, which keeps
        // the fallback from inventing annotations that were never there.
        let has_evidence = entries.iter().any(|e| {
            let t = e.text.trim();
            t.starts_with("TDBXDATAMAP") || is_property_name(t)
        });
        if has_evidence {
            stream = Some(TchStringStream {
                start_bit: entries.first().map(|e| e.start_bit).unwrap_or(0),
                end_bit: entries.last().map(|e| e.end_bit).unwrap_or(0),
                entries,
            });
            inline_generation = true;
        }
    }
    let properties = stream
        .as_ref()
        .map(|s| parse_properties(&s.entries))
        .unwrap_or_default();
    let text_items = stream
        .as_ref()
        .map(|s| text_items(&s.entries))
        .unwrap_or_default();
    let scan_end = if inline_generation {
        // Inline single-byte layout: strings interleave with the geometry fields,
        // so the earliest string hit is not a geometry boundary.
        data.len() as i64 * 8
    } else {
        // 2007+ trailing-stream layout: the stream start bounds the geometry region.
        stream
            .as_ref()
            .map(|s| s.start_bit)
            .unwrap_or(data.len() as i64 * 8)
    };
    let mut point_triples = if inline_generation {
        scan_point_triples_strict_before(data, scan_end)
    } else {
        scan_point_triples_before(data, scan_end)
    };
    if inline_generation {
        // Inline layout interleaves strings with geometry: string bytes scanned
        // one bit off produce accidental triples with huge or junk ordinates.
        // Genuine position fields never overlap a string's bit span, so drop
        // any triple whose window intersects one.
        if let Some(st) = stream.as_ref() {
            let spans: Vec<(i64, i64)> = st
                .entries
                .iter()
                .map(|e| (e.start_bit, e.end_bit))
                .collect();
            // A genuine field never overlaps a genuine string — but coordinate
            // bits easily read as short noise strings (a valid triple's own bytes
            // can spell two GBK characters), and dropping the triple then kills
            // the entity's only position. Long strings are essentially never
            // noise, so only they veto a triple; short ones lose the tie because
            // the compressed-triple shape is the stricter evidence.
            point_triples.retain(|t| {
                !spans
                    .iter()
                    .filter(|&&(a, b)| (b - a) >= MIN_VETO_STRING_SPAN_BITS)
                    .any(|&(a, b)| t.start_bit < b && a < t.end_bit)
            });
        }
    }
    TchBinaryPayload {
        stream,
        properties,
        text_items,
        point_triples,
        inline_generation,
        trailing_stream_generation,
    }
}


/// One vertex of a Tianzheng object outline: position plus the bulge of the
/// edge that starts at it (tangent of a quarter of the arc's included angle;
/// zero is a straight segment).
#[derive(Clone, Copy, Debug)]
pub struct TchOutlineVertex {
    pub x: f64,
    pub y: f64,
    pub bulge: f64,
}

/// A polygon outline recovered from a class payload, in the
/// `TchExport2::ReadPoly2D` layout: a flags byte, a vertex count byte, then
/// that many vertices of raw little-endian X, raw little-endian Y and a
/// compressed bitdouble bulge. Straight vertices take 130 bits, arc vertices
/// 194, which makes the layout self-delimiting under a bit scan.
#[derive(Clone, Debug)]
pub struct TchOutline {
    pub flags: u8,
    pub bit_offset: i64,
    pub vertices: Vec<TchOutlineVertex>,
}

fn outline_plausible(value: f64) -> bool {
    // A drawing coordinate in millimetres. Loose on purpose: it only has to
    // reject misaligned reads, which are almost always astronomical or denormal.
    value.is_finite() && value.abs() > 1.0 && value.abs() < 1.0e7
}

/// Scans every bit offset for an outline polygon and keeps the longest run of
/// vertices that all decode to plausible coordinates. A match that starts
/// inside a real outline yields a shorter run of that outline's vertices, so
/// the longest candidate is the whole one. Validated against the reference
/// reverse-engineering documentation and column payloads whose recovered
/// vertices form exact rectangular sections.
pub fn scan_outline_polygon(data: &[u8]) -> Option<TchOutline> {
    const STRAIGHT_VERTEX_BITS: i64 = 130;
    let limit = data.len() as i64 * 8;
    if limit < 256 {
        return None;
    }
    let mut best: Option<TchOutline> = None;
    let mut offset = 0i64;
    while offset < limit - STRAIGHT_VERTEX_BITS {
        if let Some(candidate) = try_read_outline_at(data, offset, limit) {
            let replace = match &best {
                None => true,
                Some(current) => candidate.vertices.len() > current.vertices.len(),
            };
            if replace {
                best = Some(candidate);
            }
        }
        offset += 1;
    }
    best
}

fn try_read_outline_at(data: &[u8], offset: i64, limit: i64) -> Option<TchOutline> {
    const STRAIGHT_VERTEX_BITS: i64 = 130;
    let mut reader = TchBitReader::new(data, offset);
    if reader.position + 16 > limit {
        return None;
    }
    let flags = reader.read_bits(8)? as u8;
    let count = reader.read_bits(8)? as usize;
    // A polygon section needs at least three vertices — with one exception:
    // two vertices both carrying arc bulges close into a circular section
    // (round columns). A straight two-vertex "outline" is a line segment, and
    // accepting one turns a partially scanned rectangle (e.g. an edge exactly
    // on a coordinate axis) into a falsely drawn line.
    if count < 2 || count > 64 {
        return None;
    }
    let mut vertices = Vec::with_capacity(count);
    for _ in 0..count {
        if reader.position + STRAIGHT_VERTEX_BITS > limit {
            return None;
        }
        let x = reader.read_raw_double()?;
        let y = reader.read_raw_double()?;
        let bulge = reader.read_bit_double()?;
        if !outline_plausible(x) || !outline_plausible(y) {
            return None;
        }
        vertices.push(TchOutlineVertex { x, y, bulge });
    }
    if vertices.len() == 2 && vertices.iter().any(|v| v.bulge == 0.0) {
        return None;
    }
    Some(TchOutline {
        flags,
        bit_offset: offset,
        vertices,
    })
}



/// Tessellates a ReadPoly2D outline into polyline vertices, expanding arc
/// bulges. A bulge is tan(included_angle / 4) for the arc from one vertex to
/// the next (positive = counterclockwise); zero-bulge edges pass through as
/// straight segments. `arc_segments` is the maximum subdivision per full
/// circle — a semicircle uses half of it, so small arcs stay cheap.
pub fn tessellate_outline(outline: &TchOutline, arc_segments: usize) -> Vec<[f64; 2]> {
    let n = outline.vertices.len();
    if n < 2 {
        return Vec::new();
    }
    let policy = cad_kernel::curves::ArcStepPolicy::FullCircleDivisions {
        per_turn: arc_segments,
        min: 2,
    };
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(n);
    for i in 0..n {
        let v = outline.vertices[i];
        let p0 = [v.x, v.y];
        out.push(p0);
        if v.bulge.abs() < 1e-12 {
            continue;
        }
        let w = outline.vertices[(i + 1) % n];
        let p1 = [w.x, w.y];
        if (p1[0] - p0[0]).hypot(p1[1] - p0[1]) < 1e-12 {
            continue;
        }
        if let Some(arc) = cad_kernel::curves::bulge_arc(p0, p1, v.bulge) {
            cad_kernel::curves::emit_bulge_arc_interior(
                p0,
                p1,
                arc,
                policy,
                true,
                |pt| out.push(pt),
            );
        }
    }
    out
}

/// Extracts an AC1018 inline-generation pipe run from scanned compressed
/// vertex triples. Two storage families exist in the corpus:
///
/// A) Vertex-chain: vertices are consecutive triples in one uninterrupted
///    compressed-double chain — each triple's end bit is exactly the next
///    triple's start bit, every Z is the compressed zero, consecutive vertices
///    share one ordinate. A trailing isolated triple after the chain break is
///    the label anchor, not a vertex. Cross-pipe validation: chain vertices
///    coincide bit-exactly with vertices of connecting pipes.
///
/// B) Elevation-pair: the start vertex is stored twice contiguously —
///    (x,y,z=0) then (x,y,z=elevation) — and the end follows as a later
///    isolated triple. The bit-exact duplicated start under two different Z
///    copies is a structural signature overlap artifacts cannot forge;
///    validated by fittings landing exactly on the extracted endpoints.
///
/// Overlap artifacts reuse chain values at shifted bit windows, so they never
/// participate in exact end==start adjacency — chain contiguity is the noise
/// gate for both families. Diagonal runs are accepted when the chain carries
/// one consistent elevation and no vertex ordinate collides with the pipe's
/// elevation values: re-windowed overlap artifacts rotate stored ordinates
/// through triple slots, so an elevation value appearing as a horizontal
/// ordinate is the structural signature of a rotated artifact. Family B keeps
/// the axis-sharing requirement on its end candidate because its artifact
/// density proved higher in corpus validation.
/// Trim runaway diagonal bookend vertices wrapping a rectilinear pipe core.
/// In AC1018 inline `TCH_PIPE` bit-streams, a genuine rectilinear pipe run can be
/// bracketed by bit-misread boundary triples that jump orders of magnitude away
/// along a diagonal. Only trims a leading/trailing non-rectilinear segment whose
/// length exceeds `50x` the longest rectilinear segment in the same chain, leaving
/// legitimate diagonal pipes and proportional bends untouched.
pub(crate) fn trim_diagonal_outlier_bookends(mut verts: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if verts.len() < 3 {
        return verts;
    }
    let is_rect = |a: [f64; 2], b: [f64; 2]| {
        (a[0] - b[0]).abs() < 1e-6 || (a[1] - b[1]).abs() < 1e-6
    };
    let seg_len = |a: [f64; 2], b: [f64; 2]| (b[0] - a[0]).hypot(b[1] - a[1]);
    let mut rect_lens: Vec<f64> = verts
        .windows(2)
        .filter(|w| is_rect(w[0], w[1]))
        .map(|w| seg_len(w[0], w[1]))
        .filter(|&len| len > 1e-6)
        .collect();
    // Require >= 2 rectilinear segments before treating diagonal endpoints as bit-stream outliers
    // so a legitimate 45° pipe ending in a short rectilinear stub is never trimmed.
    if rect_lens.len() < 2 {
        return verts;
    }
    rect_lens.sort_by(f64::total_cmp);
    let max_rect_len = *rect_lens.last().unwrap_or(&0.0);
    let cap = max_rect_len * 50.0;
    while verts.len() >= 3
        && !is_rect(verts[0], verts[1])
        && seg_len(verts[0], verts[1]) > cap
    {
        verts.remove(0);
    }
    while verts.len() >= 3
        && !is_rect(verts[verts.len() - 2], verts[verts.len() - 1])
        && seg_len(verts[verts.len() - 2], verts[verts.len() - 1]) > cap
    {
        verts.pop();
    }
    verts
}

pub fn extract_inline_pipe_run(triples: &[TchPointTriple]) -> Option<Vec<[f64; 2]>> {
    let mut seq: Vec<(i64, i64, [f64; 2], f64)> = triples
        .iter()
        .map(|t| (t.start_bit, t.end_bit, [t.values[0], t.values[1]], t.values[2]))
        .collect();
    seq.sort_by_key(|t| t.0);
    let same_xy = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;

    // Collision evidence uses only z values seen in at least two triples:
    // genuine elevations repeat across duplicated copies or consistent chains,
    // while overlap noise lands in the z slot once. A one-off noise z must not
    // exclude genuine vertices whose ordinate happens to share its value.
    // Zero is excluded: it is the compressed-zero elevation most pipes carry,
    // and a pipe legitimately touching the x=0 or y=0 axis must not collide
    // with it. Non-finite scan noise is excluded as well.
    let repeated_z: Vec<f64> = {
        let mut zs: Vec<f64> = seq
            .iter()
            .map(|t| t.3)
            .filter(|z| z.is_finite() && z.abs() > 1e-9)
            .collect();
        zs.sort_by(f64::total_cmp);
        let mut out: Vec<f64> = Vec::new();
        let mut i = 0;
        while i < zs.len() {
            let mut j = i + 1;
            while j < zs.len() && (zs[j] - zs[i]).abs() < 1e-9 {
                j += 1;
            }
            if j - i >= 2 && !out.iter().any(|v| (*v - zs[i]).abs() < 1e-9) {
                out.push(zs[i]);
            }
            i = j;
        }
        out
    };

    // Adjacency index: triples keyed by start bit, so chaining costs O(N)
    // lookups instead of a pairwise scan.
    let mut by_start_bit: std::collections::HashMap<i64, Vec<usize>> = std::collections::HashMap::new();
    for (idx, t) in seq.iter().enumerate() {
        by_start_bit.entry(t.0).or_default().push(idx);
    }
    let mut chains: Vec<Vec<(i64, [f64; 2], f64)>> = Vec::new();
    let mut used = vec![false; seq.len()];
    for start in 0..seq.len() {
        if used[start] {
            continue;
        }
        let mut chain: Vec<(i64, [f64; 2], f64)> = Vec::new();
        let mut cur = start;
        loop {
            if used[cur] {
                break;
            }
            used[cur] = true;
            chain.push((seq[cur].0, seq[cur].2, seq[cur].3));
            // Longest forward link wins when several triples start at the same
            // bit (nested overlap windows).
            let mut next: Option<usize> = None;
            if let Some(cands) = by_start_bit.get(&seq[cur].1) {
                for &cand in cands {
                    if cand != cur && !used[cand] {
                        next = Some(match next {
                            Some(prev) if seq[prev].1 - seq[prev].0 >= seq[cand].1 - seq[cand].0 => prev,
                            _ => cand,
                        });
                    }
                }
            }
            match next {
                Some(n) => cur = n,
                None => break,
            }
        }
        chains.push(chain);
    }

    // Family A: longest chain of distinct axis-aligned vertices with one
    // consistent elevation. Artifact chains re-window genuine ordinates into
    // the Z slot, so their Z values are never consistent.
    let mut best: Vec<[f64; 2]> = Vec::new();
    for chain in &chains {
        let mut verts: Vec<[f64; 2]> = Vec::new();
        let mut zs: Vec<f64> = Vec::new();
        for c in chain {
            if verts.last().map_or(true, |l| !same_xy(*l, c.1)) {
                verts.push(c.1);
                zs.push(c.2);
            }
        }
        if verts.len() >= 2 {
            let z_consistent = zs.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9);
            // The collision gate applies only to chains with a diagonal
            // segment. A fully rectilinear chain decodes on axis sharing and
            // elevation consistency alone — as it did before diagonal runs
            // were accepted — so it cannot regress where a gridline ordinate
            // numerically equals a pipe elevation (both are exact multiples
            // of a few hundred millimetres near the origin). Diagonal chains
            // are where the re-windowed overlap artifacts live: an elevation
            // value reappearing as a horizontal ordinate is the signature of
            // such a rotation, so those chains keep the gate.
            let rectilinear = verts
                .windows(2)
                .all(|w| (w[0][0] - w[1][0]).abs() < 1e-6 || (w[0][1] - w[1][1]).abs() < 1e-6);
            let rotated = !rectilinear
                && verts.iter().any(|v| {
                    repeated_z
                        .iter()
                        .any(|z| (v[0] - z).abs() < 1e-6 || (v[1] - z).abs() < 1e-6)
                });
            if z_consistent && !rotated {
                let cleaned = trim_diagonal_outlier_bookends(verts);
                if cleaned.len() >= 2 && cleaned.len() > best.len() {
                    best = cleaned;
                }
            }
        }
    }
    if best.len() >= 2 {
        return Some(best);
    }

    // Family B fallback: duplicated start in a contiguous pair under different
    // Z, then the FIRST axis-aligned distinct triple after the pair is the end
    // — the class layout writes start copies then the end, with label anchors
    // and scan artifacts trailing behind; taking the last candidate instead
    // lets a late re-read window preempt the genuine end.
    // Duplicated-start detection uses the same adjacency index as the chain
    // pass: a copy pair is two triples where the second starts exactly at the
    // first's end bit, so only `by_start_bit` occupants need checking.
    let mut start_xy: Option<[f64; 2]> = None;
    let mut start_end_bit: i64 = 0;
    'outer: for i in 0..seq.len() {
        if let Some(cands) = by_start_bit.get(&seq[i].1) {
            for &j in cands {
                if j != i
                    && same_xy(seq[i].2, seq[j].2)
                    && (seq[i].3 - seq[j].3).abs() > 1e-9
                {
                    start_xy = Some(seq[i].2);
                    start_end_bit = seq[j].1;
                    break 'outer;
                }
            }
        }
    }
    // The end vertex is the FIRST axis-aligned distinct triple after the start
    // pair: the class layout writes start copies then the end, with label anchors
    // and scan artifacts trailing behind. Taking the last candidate instead lets
    // a late re-read window preempt the genuine end and draw the segment
    // truncated or reversed. A stricter elevation-consistency requirement was
    // tried and rejected: it cost 112 corpus pipes whose endpoints coincide
    // bit-exactly with the validated network, so the genuine end evidently does
    // not carry a predictable Z. The residual theoretical risk — a diagonal
    // run's end skipped in favour of an axis-sharing artifact — stays documented
    // until the class layout is mapped exactly.
    let end_xy = start_xy.and_then(|s| {
        // Axis-aligned candidates in bit order. A non-colliding candidate is
        // preferred, but when every candidate collides the first is kept
        // anyway: the segment is axis-aligned by construction, and an end on
        // a gridline ordinate that numerically equals the pipe elevation is
        // legitimate — collision evidence must not regress segments this
        // fallback decoded before the diagonal-run gate existed.
        let mut candidates = seq
            .iter()
            .filter(|t| t.0 > start_end_bit)
            .filter(|t| {
                !same_xy(t.2, s) && ((t.2[0] - s[0]).abs() < 1e-6 || (t.2[1] - s[1]).abs() < 1e-6)
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|t| t.0);
        let collides = |xy: [f64; 2]| {
            repeated_z
                .iter()
                .any(|z| (xy[0] - z).abs() < 1e-6 || (xy[1] - z).abs() < 1e-6)
        };
        candidates
            .iter()
            .find(|t| !collides(t.2))
            .or_else(|| candidates.first())
            .map(|t| t.2)
    });
    match (start_xy, end_xy) {
        (Some(s), Some(e)) => {
            let len = (e[0] - s[0]).hypot(e[1] - s[1]);
            // The degenerate guard is unit-agnostic: endpoints already differ
            // beyond the coincidence epsilon, so any positive finite length is
            // a real segment — short metric runs must survive. The ceiling is
            // empirically load-bearing instead: removing it was tried and
            // immediately admitted scan-artifact endpoints hundreds of
            // thousands of units outside every sheet frame. Unlike the
            // vertex-chain family (whose contiguity self-validates over any
            // length), the elevation-pair fallback keeps it until the class
            // layout is mapped exactly.
            const MAX_ELEVATION_PAIR_SPAN: f64 = 100_000.0;
            if len > 0.0 && len.is_finite() && len < MAX_ELEVATION_PAIR_SPAN {
                Some(vec![s, e])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A TCH_DIMENSION2 measurement run decoded from the inline-generation layout.
///
/// Layout validated against the pre-2007 object generation found across every
/// corpus drawing (container-independent: the same layout appears in AC1018 and
/// AC1021 files, distinguished from the trailing-stream generation by an empty
/// string stream — these objects write their numbers inline as bit doubles):
///
/// - bit 300: anchor X as a `BitDouble` (uncompressed in practice)
/// - bit 366: anchor Y as a `BitDouble`
/// - bit 434: run direction in radians as a `BitDouble` (compressed forms occur
///   for exact 0.0/1.0, so it must be read as a bit double, never raw)
/// - bit 153: dimension-line offset as a `BitDouble`
/// - bit 576: consecutive uncompressed bit doubles, one per measured segment,
///   ending at the first compressed (two-bit) value
///
/// The anchor assignment is validated by mirrored object pairs in the corpus:
/// two objects whose measurement sequences are exact reverses carry opposite
/// directions (pi/2 vs 3pi/2) and anchor-Y values differing by exactly the
/// measurement total, so bit 366 is the along-run coordinate for vertical runs
/// and bit 300 the perpendicular one — an absolute (x, y) anchor.
pub struct TchDimension2Run {
    pub anchor: [f64; 2],
    pub direction: f64,
    pub dimline_offset: f64,
    pub segments: Vec<f64>,
}

/// Most segments a single dimension object may carry: a guard against
/// misaligned reads, mirroring the reference implementation's cap.
const DIMENSION2_MAX_SEGMENTS: usize = 64;

pub fn extract_dimension2_run_inline(data: &[u8]) -> Option<TchDimension2Run> {
    let mut xr = TchBitReader::new(data, 300);
    let x = xr.read_bit_double()?;
    let mut yr = TchBitReader::new(data, 366);
    let y = yr.read_bit_double()?;
    let mut dr = TchBitReader::new(data, 434);
    let direction = dr.read_bit_double()?;
    let mut offr = TchBitReader::new(data, 153);
    let dimline_offset = offr.read_bit_double()?;

    if !(x.is_finite() && y.is_finite() && direction.is_finite() && dimline_offset.is_finite()) {
        return None;
    }
    // The shared horizontal-plausibility guard is the whole coordinate gate:
    // drawings anchored within a metre of the origin are legitimate, and the
    // fixed bit offsets already carry the layout evidence — a lower magnitude
    // bound beyond noise rejection would silently drop valid near-origin runs.
    if !plausible_horizontal(x) || !plausible_horizontal(y) {
        return None;
    }
    if direction.abs() > 4.0 * std::f64::consts::TAU {
        return None;
    }

    // The measurement run is a sequence of consecutive uncompressed bit
    // doubles ending at the first compressed (two-bit) value. Its start is
    // bit 576 in the plain layout, but preceding fields compress to variable
    // widths in some subtypes, shifting the run by a few bits in either
    // direction — corpus evidence: direction written compressed moves later
    // fields, and extra compressed parameters appear in some objects. The run
    // start is therefore located structurally: scan the narrow neighborhood
    // for the longest consecutive-run signature. This is validated, not
    // heuristic — payload length grows exactly 66 bits per segment across the
    // whole corpus (184B/1 segment through 294B/12 segments in perfect
    // monotonic correlation), so the longest-run reading is the true one.
    let read_run = |start_bit: i64| -> Vec<f64> {
        let mut segments = Vec::new();
        let mut reader = TchBitReader::new(data, start_bit);
        while segments.len() < DIMENSION2_MAX_SEGMENTS {
            let start = reader.position;
            let Some(value) = reader.read_bit_double() else {
                break;
            };
            // The run ends at the first compressed bit double: measurements are
            // written uncompressed, and the fields following the run compress.
            if reader.position - start != 66 {
                break;
            }
            // Segment lengths are positive by the format's construction: the run
            // advances along the direction, so a negative length would fold the
            // chain backwards onto itself.
            if !(value.is_finite() && value > 0.1 && value < 100_000.0) {
                break;
            }
            segments.push(value);
        }
        segments
    };
    // Two structural constraints keep misaligned windows from winning: field
    // boundaries are always even bit offsets (every field is a bit double of
    // either 2 or 66 bits, both even, so compression shifts preserve parity),
    // and equal-length candidates resolve toward the canonical start — the
    // uncompressed layout dominates the corpus and compression shifts are
    // small. Corpus distribution after these rules: 314 objects at bit 576,
    // 47 at 578, two documented outliers.
    let mut segments: Vec<f64> = Vec::new();
    let mut segments_start = 576i64;
    for start_bit in (560..=644).step_by(2) {
        let candidate = read_run(start_bit);
        let better = candidate.len() > segments.len()
            || (candidate.len() == segments.len()
                && !candidate.is_empty()
                && (start_bit - 576).abs() < (segments_start - 576).abs());
        if better {
            segments = candidate;
            segments_start = start_bit;
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(TchDimension2Run {
        anchor: [x, y],
        direction,
        dimline_offset,
        segments,
    })
}

/// Smallest magnitude a raw (selector-0) anchor ordinate or segment length may
/// carry. A canonical BitDouble writer always compresses exact 0.0 and 1.0, so
/// a raw selector-0 encoding of 0.0 or of a near-zero/subnormal value is not a
/// genuine coordinate or length field; such reads appear when a misaligned
/// window covers zero-filled or constant bits (for example the bits right
/// before a compressed-zero anchor ordinate).
const DIMENSION2_RAW_MIN_ABS: f64 = 1e-6;

/// Noise bound for raw anchor ordinates, the same magnitude as
/// `plausible_horizontal`.
const DIMENSION2_COORD_MAX_ABS: f64 = 1e8;

/// Ceiling for a raw segment length: the span of the coordinate gate. A run
/// cannot measure more than the coordinate range it lives in, and the bound
/// rejects astronomic raw reads such as a misaligned window consuming a
/// trailer.
const DIMENSION2_SEGMENT_MAX: f64 = 2.0 * DIMENSION2_COORD_MAX_ABS;

/// Drawing-scale denominators of the GB/T 50001 building-drawing ratio series
/// (common and allowable ratios through 1:5000). This is a published standard,
/// not a tuned threshold: an object scale is accepted only on exact membership.
/// Every member is 1.0 or has top byte 0x40 (0x3F for 1.0), so a member raw
/// reading never ends in the compressed `01` shape.
const DIMENSION2_STANDARD_SCALES: &[f64] = &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0, 60.0, 80.0, 100.0, 150.0, 200.0, 250.0, 300.0, 400.0, 500.0, 600.0, 1000.0, 2000.0, 5000.0];

/// Fixed bit patterns observed between the object-scale field and the anchor
/// field of stream-generation dimension objects, as `(pattern, bit length)`.
/// These are observed format constants of the object layout (the same pattern
/// in every object that carries it), not tuned thresholds.
const DIMENSION2_SCALE_SUFFIX_LONG: (u64, usize) = (0x8024_1501, 32);
const DIMENSION2_SCALE_SUFFIX_SHORT: (u64, usize) = (0x8_0201, 20);

/// How the object-level drawing scale of a stream-generation dimension object
/// was encoded: a raw double, or the compressed 1.0 selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension2ScaleSource {
    Raw,
    Compressed,
}

impl Dimension2ScaleSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Compressed => "compressed",
        }
    }
}

/// A TCH_DIMENSION2 measurement run decoded from the 2007+ trailing-stream
/// generation. `anchor_bit`/`end_bit` delimit the decoded field sequence;
/// `dimline_offset_paper` is the raw dimension-line offset field in paper
/// units, converted to drawing units by [`TchDimension2StreamRun::dimline_offset`].
/// `object_scale` and `object_scale_source` are both `Some` when the object
/// scale resolved and both `None` otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct TchDimension2StreamRun {
    pub anchor_bit: i64,
    pub end_bit: i64,
    pub anchor: [f64; 2],
    pub direction: f64,
    pub dimline_offset_paper: f64,
    pub segments: Vec<f64>,
    pub object_scale: Option<f64>,
    pub object_scale_source: Option<Dimension2ScaleSource>,
}

impl TchDimension2StreamRun {
    /// Dimension-line offset in drawing units: `dimline_offset_paper` times
    /// the resolved object scale. The only failure reasons are
    /// `object_scale_unresolved` (no object scale) and
    /// `dimline_offset_out_of_range` (non-finite product or
    /// `|offset| >= DIMENSION2_COORD_MAX_ABS`).
    pub fn dimline_offset(&self) -> Result<f64, &'static str> {
        let scale = self.object_scale.ok_or("object_scale_unresolved")?;
        let offset = self.dimline_offset_paper * scale;
        if !offset.is_finite() || offset.abs() >= DIMENSION2_COORD_MAX_ABS {
            return Err("dimline_offset_out_of_range");
        }
        Ok(offset)
    }
}

/// Why [`extract_dimension2_run_stream`] (or [`extract_dimension2_run_t7`])
/// produced no run. `Ambiguous` is final; only a `NotFound` strict reading of a
/// TZArch V7.0 object is retried with the T7 reader by the entity decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension2StreamFailure {
    /// No bit position satisfies the structural predicate.
    NotFound,
    /// Candidates exist but do not single out one run.
    Ambiguous,
}

impl Dimension2StreamFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Dimension2StreamFailure::NotFound => "not_found",
            Dimension2StreamFailure::Ambiguous => "ambiguous",
        }
    }
}

/// Non-segment fields of one structural candidate window.
struct Dimension2StreamFields {
    anchor: [f64; 2],
    direction: f64,
    dimline_offset_paper: f64,
    end_bit: i64,
}

/// Anchor ordinate gate: a raw value inside the noise band and above the raw
/// floor, or the compressed 0.0. A compressed 1.0 is never a stored ordinate.
fn dimension2_stream_coord((value, selector): (f64, u8)) -> Option<f64> {
    match selector {
        0 if value.is_finite()
            && (DIMENSION2_RAW_MIN_ABS..DIMENSION2_COORD_MAX_ABS).contains(&value.abs()) =>
        {
            Some(value)
        }
        2 => Some(value),
        _ => None,
    }
}

/// Segment gate: a positive raw length between the raw floor and the segment
/// ceiling, or the compressed 1.0. A compressed 0.0 is never a measurement.
fn dimension2_stream_segment((value, selector): (f64, u8)) -> Option<f64> {
    match selector {
        0 if value.is_finite() && (DIMENSION2_RAW_MIN_ABS..DIMENSION2_SEGMENT_MAX).contains(&value) => {
            Some(value)
        }
        1 => Some(value),
        _ => None,
    }
}

/// Direction gate: the compressed 0.0 or 1.0, or a raw finite angle with
/// `DIMENSION2_RAW_MIN_ABS <= |d| <= 4 tau`. A canonical writer compresses
/// exact 0.0 and 1.0, so a raw zero or subnormal is a misaligned read.
fn dimension2_stream_direction((value, selector): (f64, u8)) -> Option<f64> {
    match selector {
        0 if value.is_finite()
            && (DIMENSION2_RAW_MIN_ABS..=4.0 * std::f64::consts::TAU).contains(&value.abs()) =>
        {
            Some(value)
        }
        1 | 2 => Some(value),
        _ => None,
    }
}

/// Evaluate the structural predicate at `anchor_bit`. Segments are pushed into
/// `segments` only when a sink is supplied, so the per-position scan does not
/// allocate.
fn read_dimension2_stream_fields(
    data: &[u8],
    anchor_bit: i64,
    mut segments: Option<&mut Vec<f64>>,
) -> Option<Dimension2StreamFields> {
    let mut reader = TchBitReader::new(data, anchor_bit);
    let x = dimension2_stream_coord(reader.read_bit_double_strict()?)?;
    let y = dimension2_stream_coord(reader.read_bit_double_strict()?)?;
    let (_, z_selector) = reader.read_bit_double_strict()?;
    if z_selector != 2 {
        return None;
    }
    let direction = dimension2_stream_direction(reader.read_bit_double_strict()?)?;
    let (dimline_offset_paper, _) = reader.read_bit_double_strict()?;
    if !dimline_offset_paper.is_finite() || dimline_offset_paper.abs() >= DIMENSION2_COORD_MAX_ABS {
        return None;
    }
    let count = reader.read_bit_long()?;
    if !(1..=DIMENSION2_MAX_SEGMENTS as i64).contains(&count) {
        return None;
    }
    for _ in 0..count {
        let segment = dimension2_stream_segment(reader.read_bit_double_strict()?)?;
        if let Some(sink) = segments.as_deref_mut() {
            sink.push(segment);
        }
    }
    Some(Dimension2StreamFields {
        anchor: [x, y],
        direction,
        dimline_offset_paper,
        end_bit: reader.position,
    })
}

/// Resolve the object-level drawing scale stored in the field that precedes
/// the anchor of a stream-generation dimension object.
///
/// The scale field ends where one of the two observed fixed patterns
/// ([`DIMENSION2_SCALE_SUFFIX_LONG`], then [`DIMENSION2_SCALE_SUFFIX_SHORT`])
/// ends at the anchor; without either pattern the scale is unknown. The field
/// is a `BitDouble` ending at that point, read both ways:
///
/// - uncompressed ([`Dimension2ScaleSource::Raw`]): selector `00` 66 bits
///   before the field end and a finite raw double that is a member of
///   [`DIMENSION2_STANDARD_SCALES`];
/// - compressed ([`Dimension2ScaleSource::Compressed`]): selector `01` (1.0)
///   in the last two bits of the field.
///
/// Exactly one valid reading resolves the scale; none or both yields `None`.
/// A raw value outside the series is an unverified scale and does not resolve.
///
/// Accepted alias: an out-of-series raw value whose last two bits are `01`
/// (e.g. 1e9 = 0x41CDCD6500000000, 2e5 = 0x41086A0000000000) resolves to the
/// compressed 1.0 reading. Series members end in byte 0x3F or 0x40 (low bits
/// `11`/`00`), so a member raw reading never presents the compressed shape;
/// the alias stays auditable through the `Compressed` source.
fn resolve_dimension2_object_scale(data: &[u8], anchor_bit: i64) -> Option<(f64, Dimension2ScaleSource)> {
    let field_end = [DIMENSION2_SCALE_SUFFIX_LONG, DIMENSION2_SCALE_SUFFIX_SHORT]
        .iter()
        .find(|&&(pattern, len)| peek_bits(data, anchor_bit - len as i64, len) == Some(pattern))
        .map(|&(_, len)| anchor_bit - len as i64)?;
    let uncompressed = if peek_bits(data, field_end - 66, 2) == Some(0) {
        TchBitReader::new(data, field_end - 64)
            .read_raw_double()
            .filter(|&v| v.is_finite() && DIMENSION2_STANDARD_SCALES.iter().any(|s| (v - s).abs() < 1e-9))
            .map(|v| (v, Dimension2ScaleSource::Raw))
    } else {
        None
    };
    let compressed =
        (peek_bits(data, field_end - 2, 2) == Some(1)).then_some((1.0, Dimension2ScaleSource::Compressed));
    match (uncompressed, compressed) {
        (Some(v), None) | (None, Some(v)) => Some(v),
        _ => None,
    }
}

/// Select the genuine run among candidate spans `[anchor_bit, end_bit)` given
/// in anchor order.
///
/// Spans are grouped in anchor order into overlap clusters (a span joins the
/// current cluster when its anchor bit is before the cluster's greatest end
/// bit). Misreads that start inside or just before the genuine run overlap it
/// and end earlier, so within a single cluster the candidate with the strictly
/// greatest end bit is the run. No candidate is `NotFound`; two or more
/// clusters, or a tie on the greatest end bit, is `Ambiguous`.
fn select_dimension2_span(spans: &[(i64, i64)]) -> Result<(i64, i64), Dimension2StreamFailure> {
    let Some(&(_, first_end)) = spans.first() else {
        return Err(Dimension2StreamFailure::NotFound);
    };
    let mut cluster_end = first_end;
    for &(anchor_bit, end_bit) in &spans[1..] {
        if anchor_bit >= cluster_end {
            return Err(Dimension2StreamFailure::Ambiguous);
        }
        cluster_end = cluster_end.max(end_bit);
    }
    let mut widest = spans.iter().filter(|&&(_, end_bit)| end_bit == cluster_end);
    let Some(&(anchor_bit, end_bit)) = widest.next() else {
        return Err(Dimension2StreamFailure::NotFound);
    };
    if widest.next().is_some() {
        return Err(Dimension2StreamFailure::Ambiguous);
    }
    Ok((anchor_bit, end_bit))
}

/// Extract a TCH_DIMENSION2 measurement run from a 2007+ trailing-stream
/// payload. Measurements come only from the inline field sequence that
/// precedes the trailing string stream; the stream contents are not consulted.
///
/// Field order (all `BitDouble` unless noted), starting at a drifting anchor
/// bit because earlier fields compress to variable widths:
///
/// `[x, y, z, direction, dimline offset (paper), BitLong n, n x segment]`
///
/// Structural predicate at bit `p` (strict readers: selector `11` rejects):
///
/// - x and y: raw, finite, `DIMENSION2_RAW_MIN_ABS <= |v| < DIMENSION2_COORD_MAX_ABS`,
///   or compressed 0.0; compressed 1.0 rejects;
/// - z: compressed 0.0 only (a raw 0.0 is a misaligned read);
/// - direction: compressed 0.0 or 1.0, or raw, finite, `DIMENSION2_RAW_MIN_ABS <= |dir| <= 4 tau`;
/// - dimline offset: finite with `|v| < DIMENSION2_COORD_MAX_ABS`;
/// - n: `1..=DIMENSION2_MAX_SEGMENTS`;
/// - each segment: raw, finite, `DIMENSION2_RAW_MIN_ABS <= v < DIMENSION2_SEGMENT_MAX`,
///   or compressed 1.0; compressed 0.0 rejects;
/// - the sequence ends at or before `stream_start_bit`.
///
/// The raw floor exists because a canonical writer compresses exact 0.0 and
/// 1.0: raw zero or subnormal reads come from misaligned windows over zero or
/// constant bits. The segment ceiling rejects astronomic raw reads.
///
/// Selection among the candidate spans is [`select_dimension2_span`]. There is
/// no fallback reading.
pub fn extract_dimension2_run_stream(data: &[u8], stream_start_bit: i64) -> Result<TchDimension2StreamRun, Dimension2StreamFailure> {
    let mut spans: Vec<(i64, i64)> = Vec::new();
    for anchor_bit in 0..stream_start_bit.max(0) {
        if let Some(fields) = read_dimension2_stream_fields(data, anchor_bit, None) {
            if fields.end_bit <= stream_start_bit {
                spans.push((anchor_bit, fields.end_bit));
            }
        }
    }
    // Spans are already in anchor order.
    let (anchor_bit, end_bit) = select_dimension2_span(&spans)?;
    let mut segments = Vec::new();
    let fields = read_dimension2_stream_fields(data, anchor_bit, Some(&mut segments))
        .ok_or(Dimension2StreamFailure::NotFound)?;
    let scale = resolve_dimension2_object_scale(data, anchor_bit);
    Ok(TchDimension2StreamRun {
        anchor_bit,
        end_bit,
        anchor: fields.anchor,
        direction: fields.direction,
        dimline_offset_paper: fields.dimline_offset_paper,
        segments,
        object_scale: scale.map(|(v, _)| v),
        object_scale_source: scale.map(|(_, s)| s),
    })
}

/// Smallest magnitude of the raw T7.0 horizontal-direction residue. The measured
/// TZArch V7.0 sample stores 1.5522909482759894e-12 (an angle computed from
/// ~4e5 mm coordinates, whose ulp is ~6e-11); the window keeps three decades on
/// each side of it. Exact 0.0 (a canonical writer compresses it, so a raw 0.0 is
/// a misaligned window over zero bits) and subnormals sit below this floor.
const T7_DIRECTION_RESIDUE_MIN: f64 = 1e-15;
/// Largest magnitude of the raw T7.0 horizontal-direction residue (see
/// [`T7_DIRECTION_RESIDUE_MIN`]). Raw directions in
/// `[T7_DIRECTION_RESIDUE_MAX, DIMENSION2_RAW_MIN_ABS)` are neither a genuine
/// angle nor floating-point residue and are rejected.
const T7_DIRECTION_RESIDUE_MAX: f64 = 1e-9;

/// T7.0 direction gate. Compressed 0.0/1.0 and in-range raw angles pass as in
/// [`dimension2_stream_direction`]; additionally a raw, normal (not subnormal),
/// non-zero residue with `T7_DIRECTION_RESIDUE_MIN <= |d| <= T7_DIRECTION_RESIDUE_MAX`
/// normalizes to exact 0.0 (horizontal). Everything else rejects.
fn t7_dimension2_direction((value, selector): (f64, u8)) -> Option<f64> {
    if selector == 0
        && value.is_normal()
        && (T7_DIRECTION_RESIDUE_MIN..=T7_DIRECTION_RESIDUE_MAX).contains(&value.abs())
    {
        return Some(0.0);
    }
    dimension2_stream_direction((value, selector))
}

/// One T7.0 candidate window at `anchor_bit`, or `None` when the predicate fails.
fn read_dimension2_t7_fields(data: &[u8], anchor_bit: i64, stream_start_bit: i64) -> Option<TchDimension2StreamRun> {
    let mut reader = TchBitReader::new(data, anchor_bit);
    let x = dimension2_stream_coord(reader.read_bit_double_strict()?)?;
    let y = dimension2_stream_coord(reader.read_bit_double_strict()?)?;
    let (_, z_selector) = reader.read_bit_double_strict()?;
    if z_selector != 2 {
        return None;
    }
    let direction = t7_dimension2_direction(reader.read_bit_double_strict()?)?;
    let (offset, _) = reader.read_bit_double_strict()?;
    if !offset.is_finite() || offset.abs() >= DIMENSION2_COORD_MAX_ABS {
        return None;
    }
    // Compressed BitLong: selector `01` followed by an 8-bit count.
    if peek_bits(data, reader.position, 2)? != 1 {
        return None;
    }
    let count = peek_bits(data, reader.position + 2, 8)? as usize;
    if !(1..=DIMENSION2_MAX_SEGMENTS).contains(&count) {
        return None;
    }
    reader.position += 10;
    let mut segments = Vec::with_capacity(count);
    for _ in 0..count {
        let (seg, sel) = reader.read_bit_double_strict()?;
        if sel != 0 || !seg.is_finite() || !(DIMENSION2_RAW_MIN_ABS..DIMENSION2_SEGMENT_MAX).contains(&seg) {
            return None;
        }
        segments.push(seg);
    }
    if reader.position > stream_start_bit {
        return None;
    }
    let scale = resolve_dimension2_object_scale(data, anchor_bit);
    Some(TchDimension2StreamRun {
        anchor_bit,
        end_bit: reader.position,
        anchor: [x, y],
        direction,
        dimline_offset_paper: offset,
        segments,
        object_scale: scale.map(|(v, _)| v),
        object_scale_source: scale.map(|(_, s)| s),
    })
}

/// Tianzheng T7.0 (`AC1032`) dimension variant observed in native TZArch V7.0
/// drawings. Unlike the earlier stream generation, a horizontal dimension
/// stores its direction as a raw `BitDouble` carrying floating-point residue
/// around zero (e.g. 1.5e-12, rejected by the earlier raw-floor direction
/// guard; accepted here only inside the bounded residue window of
/// [`t7_dimension2_direction`]), and the segment count is a compressed
/// `BitLong` (`01` selector + 8-bit count) followed by `count` raw `BitDouble`
/// segments. All other fields keep the same
/// `[x, y, z=0, direction, offset, count, segments]` order, so the run is
/// self-delimiting under the same strict readers.
///
/// Selection among candidate windows is the strict reader's
/// [`select_dimension2_span`]: two or more overlap clusters, or a tie on the
/// greatest end bit, is `Ambiguous`; no candidate is `NotFound`.
pub fn extract_dimension2_run_t7(
    data: &[u8],
    stream_start_bit: i64,
) -> Result<TchDimension2StreamRun, Dimension2StreamFailure> {
    let mut runs: Vec<TchDimension2StreamRun> = Vec::new();
    for anchor_bit in 0..stream_start_bit.max(0) {
        if let Some(run) = read_dimension2_t7_fields(data, anchor_bit, stream_start_bit) {
            runs.push(run);
        }
    }
    // Candidates are already in anchor order, as `select_dimension2_span` requires.
    let spans: Vec<(i64, i64)> = runs.iter().map(|r| (r.anchor_bit, r.end_bit)).collect();
    let (anchor_bit, _) = select_dimension2_span(&spans)?;
    runs.into_iter()
        .find(|r| r.anchor_bit == anchor_bit)
        .ok_or(Dimension2StreamFailure::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_dimension2_payload(x: f64, y: f64, direction: f64, segments: &[f64]) -> Vec<u8> {
        let mut w = BitWriter::new();
        let pad_to = |w: &mut BitWriter, bit: usize| {
            while w.bit < bit {
                w.bit(false);
            }
        };
        pad_to(&mut w, 153);
        w.bit_double_raw(-2081.5);
        pad_to(&mut w, 300);
        w.bit_double_raw(x);
        pad_to(&mut w, 366);
        w.bit_double_raw(y);
        pad_to(&mut w, 434);
        w.bit_double_raw(direction);
        pad_to(&mut w, 576);
        for &seg in segments {
            w.bit_double_raw(seg);
        }
        // Compressed terminator: the fields after the run compress, so the run
        // ends at the first two-bit value.
        w.bit_double_zero();
        w.bit_double_zero();
        w.bytes.clone()
    }

    #[test]
    fn test_extract_dimension2_run_inline_validated_layout() {
        // Reversed-measurement mirror-pair arithmetic validated this
        // anchor/direction assignment end to end on real payloads.
        let payload =
            write_dimension2_payload(3429112.10, 175455.24, std::f64::consts::FRAC_PI_2, &[1350.0, 2900.0, 1189.74]);
        let run = extract_dimension2_run_inline(&payload).expect("dimension run must decode");
        assert_eq!(run.anchor, [3429112.10, 175455.24]);
        assert!((run.direction - std::f64::consts::FRAC_PI_2).abs() < 1e-9);
        assert_eq!(run.dimline_offset, -2081.5);
        assert_eq!(run.segments, vec![1350.0, 2900.0, 1189.74]);
    }

    fn write_dimension2_payload_compressed_direction(
        x: f64,
        y: f64,
        segments: &[f64],
    ) -> Vec<u8> {
        let mut w = BitWriter::new();
        let pad_to = |w: &mut BitWriter, bit: usize| {
            while w.bit < bit {
                w.bit(false);
            }
        };
        pad_to(&mut w, 153);
        w.bit_double_raw(-2081.5);
        pad_to(&mut w, 300);
        w.bit_double_raw(x);
        pad_to(&mut w, 366);
        w.bit_double_raw(y);
        pad_to(&mut w, 434);
        // Direction exactly zero compresses to the two-bit form in practice.
        w.bit_double_zero();
        pad_to(&mut w, 576);
        for &seg in segments {
            w.bit_double_raw(seg);
        }
        w.bit_double_zero();
        w.bytes.clone()
    }

    #[test]
    fn test_extract_dimension2_run_inline_compressed_zero_direction() {
        let payload =
            write_dimension2_payload_compressed_direction(3429112.10, 175455.24, &[1250.0, 2500.0]);
        let run = extract_dimension2_run_inline(&payload)
            .expect("compressed zero direction must decode");
        assert_eq!(run.direction, 0.0);
        assert_eq!(run.segments, vec![1250.0, 2500.0]);
    }

    #[test]
    fn test_extract_dimension2_run_inline_near_origin_anchor_accepted() {
        // Drawings anchored within a metre of the origin are legitimate; the
        // coordinate gate rejects noise, not small coordinates.
        let payload = write_dimension2_payload(200.0, 300.0, 0.0, &[1500.0]);
        let run = extract_dimension2_run_inline(&payload).expect("near-origin run must decode");
        assert_eq!(run.anchor, [200.0, 300.0]);
    }

    #[test]
    fn test_extract_dimension2_run_inline_rejects_negative_segments() {
        // A negative length would fold the chain backwards; the run ends there
        // rather than emitting reversed geometry.
        let payload = write_dimension2_payload(3429112.10, 175455.24, 0.0, &[1500.0, -300.0]);
        let run = extract_dimension2_run_inline(&payload).expect("positive prefix still decodes");
        assert_eq!(run.segments, vec![1500.0]);
    }

    #[test]
    fn test_extract_dimension2_run_inline_shifted_run_start() {
        // Some subtypes carry extra compressed fields ahead of the run, shifting
        // it a few bits later (corpus evidence: starts at 578/580 occur). The
        // structural run scan must still find the full sequence.
        let mut w = BitWriter::new();
        let pad_to = |w: &mut BitWriter, bit: usize| {
            while w.bit < bit {
                w.bit(false);
            }
        };
        pad_to(&mut w, 153);
        w.bit_double_raw(-2081.5);
        pad_to(&mut w, 300);
        w.bit_double_raw(3429112.10);
        pad_to(&mut w, 366);
        w.bit_double_raw(175455.24);
        pad_to(&mut w, 434);
        w.bit_double_raw(0.0);
        pad_to(&mut w, 574);
        // One extra compressed zero shifts the run start to 578.
        w.bit_double_zero();
        pad_to(&mut w, 578);
        w.bit_double_raw(1350.0);
        w.bit_double_raw(2900.0);
        w.bit_double_zero();
        let payload = w.bytes.clone();
        let run = extract_dimension2_run_inline(&payload).expect("shifted run must decode");
        assert_eq!(run.segments, vec![1350.0, 2900.0]);
    }

    #[test]
    fn test_extract_dimension2_run_inline_single_segment() {
        let payload = write_dimension2_payload(3297509.99, 204515.24, 0.0, &[300.0]);
        let run = extract_dimension2_run_inline(&payload).expect("single-measurement run must decode");
        assert_eq!(run.segments, vec![300.0]);
    }

    #[test]
    fn test_extract_dimension2_run_inline_rejects_empty_and_truncated() {
        assert!(extract_dimension2_run_inline(&[]).is_none());
        assert!(extract_dimension2_run_inline(&[0u8; 40]).is_none());
        // Anchor present but no measurements: not a run.
        let payload = write_dimension2_payload(3429112.10, 175455.24, 0.0, &[]);
        assert!(extract_dimension2_run_inline(&payload).is_none());
        // Random bytes must not decode into a run.
        let noise: Vec<u8> = (0..200u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
        assert!(extract_dimension2_run_inline(&noise).is_none());
    }

    #[test]
    fn test_bitreader_msb_order_and_bitshort() {
        let data = [0b1010_0110u8, 0b0100_0000u8];
        let mut r = TchBitReader::new(&data, 0);
        assert_eq!(r.read_bits(3), Some(0b101));
        assert_eq!(r.read_bits(5), Some(0b00110));
        // Selector `01` means the next eight bits are the short value.
        let data = [0b0100_0001u8, 0b1100_0000u8];
        let mut r = TchBitReader::new(&data, 0);
        assert_eq!(r.read_bit_short(), Some(7));

        // Selector `00` is a little-endian short. Bit-stream bytes are still
        // consumed MSB-first, so 0x2C followed by 0x01 decodes as 300.
        let mut bits = Vec::new();
        let mut push_bit = |bit: bool| bits.push(bit);
        push_bit(false);
        push_bit(false);
        for byte in [0x2cu8, 0x01u8] {
            for shift in (0..8).rev() {
                push_bit((byte >> shift) & 1 != 0);
            }
        }
        let mut data = vec![0u8; bits.len().div_ceil(8)];
        for (idx, bit) in bits.into_iter().enumerate() {
            if bit {
                data[idx / 8] |= 0x80 >> (idx % 8);
            }
        }
        let mut r = TchBitReader::new(&data, 0);
        assert_eq!(r.read_bit_short(), Some(300));
    }

    #[test]
    fn test_cipher_shape_and_decode_guard() {
        assert!(!is_ciphertext("DN25"));
        assert!(decode_cipher("DN25", 0x0a).is_none());
    }

    #[test]
    fn test_cipher_0c13_decodes_b570_and_rejects_other_keys() {
        let encode_0c13 = |raw: &str| -> String {
            raw.bytes()
                .map(|b| {
                    let a = (b / 26) as u32 + 0xda;
                    let c = (b % 26) as u32 + 0xda;
                    format!("{}{}", char::from_u32(a).unwrap(), char::from_u32(c).unwrap())
                })
                .collect()
        };
        assert_eq!(decode_cipher_0c13(&encode_0c13("6603")).as_deref(), Some("0"));
        assert_eq!(decode_cipher_0c13(&encode_0c13("05110")).as_deref(), Some("10"));
        assert_eq!(
            decode_cipher_0c13(&encode_0c13("481750.0000000000000000")).as_deref(),
            Some("150.0000000000000000")
        );
        assert_eq!(
            decode_cipher_0c13(&encode_0c13("9132000.0000000000000000")).as_deref(),
            Some("3000.0000000000000000")
        );
        // Reject short, plaintext, legacy 0xDF-encoded digits (contains 0xF5 > 0xF3), and per-GUID shifted Unicode strings.
        assert!(decode_cipher_0c13("ÜÛÜÜ").is_none());
        assert!(decode_cipher_0c13("800.0").is_none());
        assert!(decode_cipher_0c13("\u{02cb}\u{02e0}\u{02cc}\u{02ca}\u{02cc}\u{02cc}").is_none());
        assert!(decode_cipher_0c13("\u{00e0}\u{00f5}\u{00e0}\u{00f5}\u{00e0}\u{00f5}").is_none());
        // Verify keyed 34-entry lookup across all xor groups (0, 1, 3, 4).
        let encode_keyed = |raw: &str, key: u32, xor: u8| -> String {
            raw.bytes()
                .map(|b| {
                    let v = b ^ xor;
                    format!(
                        "{}{}",
                        char::from_u32((v / 26) as u32 + key).unwrap(),
                        char::from_u32((v % 26) as u32 + key).unwrap()
                    )
                })
                .collect()
        };
        for &(guid, exp_k, exp_xor) in &[
            ("{B57091A6-F071-40A1-90B5-CF05B09C431A}", 0x0da, 0),
            ("{AEF0275F-F764-418B-8C5C-58906645A941}", 0x12a, 1),
            ("{AEB07840-F454-4557-B466-C89AE53B2FDB}", 0x292, 3),
            ("{2940BED2-C5E2-469B-9F69-CCAFD2FBAEFD}", 0x2ca, 4),
            ("{BCA0EF08-431F-429C-8B70-813715D82894}", 0x300, 1),
        ] {
            let (k, x) = lookup_0c13_key(guid).expect("guid in 34-entry table");
            assert_eq!((k, x), (exp_k, exp_xor));
            assert_eq!(
                decode_cipher_0c13_keyed(&encode_keyed("001000.0", k, x), k, x).as_deref(),
                Some("100.0")
            );
        }
        assert!(lookup_0c13_key("{00000000-0000-0000-0000-000000000000}").is_none());
    }

    #[test]
    fn test_property_name_shapes() {
        assert!(is_property_name("PIPE_SYSTEM_NAME"));
        assert!(is_property_name("T20V9_dRealDist2DimLine"));
        assert!(!is_property_name("DN25"));
        assert!(!is_property_name("消防"));
    }

    #[test]
    fn test_payload_tail_text_keeps_short_uppercase_and_drops_properties() {
        let entry = |text: &str| TchStringEntry {
            start_bit: 0,
            end_bit: 0,
            text: text.to_string(),
        };
        let entries = vec![
            entry("PIPE_SYSTEM_NAME"),
            entry("消防"),
            entry("TDBXDATAMAP_BLOCK_END_"),
            entry("{209943AA-4212-4AFA-BB0C-AB88470D5E81}"),
            entry("EXIT"),
            entry("X"),
        ];
        assert_eq!(text_items(&entries), vec!["EXIT".to_string(), "X".to_string()]);
        assert!(!text_items(&entries).iter().any(|s| s == "消防"));
    }

    #[test]
    fn test_raw_xy_position_shape() {
        struct W {
            bytes: Vec<u8>,
            bit: usize,
        }
        impl W {
            fn bit(&mut self, value: bool) {
                if self.bit % 8 == 0 {
                    self.bytes.push(0);
                }
                if value {
                    let idx = self.bytes.len() - 1;
                    self.bytes[idx] |= 1 << (7 - (self.bit % 8));
                }
                self.bit += 1;
            }
            fn raw_double(&mut self, value: f64) {
                for byte in value.to_le_bytes() {
                    for shift in (0..8).rev() {
                        self.bit((byte >> shift) & 1 != 0);
                    }
                }
            }
        }
        let mut w = W {
            bytes: Vec::new(),
            bit: 0,
        };
        for _ in 0..5 {
            w.bit(false);
        }
        w.raw_double(460820.8650184506);
        w.raw_double(3329033.0599951497);
        w.bit(false);
        w.bit(false);
        w.raw_double(3.0);
        let found = scan_raw_xy_positions_before(&w.bytes, w.bit as i64);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].start_bit, 5);
        assert_eq!(found[0].height_after, Some(3.0));
    }

    /// MSB-first bit writer for synthetic binary payloads.
    struct BitWriter {
        bytes: Vec<u8>,
        bit: usize,
    }
    impl BitWriter {
        fn new() -> Self {
            BitWriter {
                bytes: Vec::new(),
                bit: 0,
            }
        }
        fn bit(&mut self, value: bool) {
            if self.bit % 8 == 0 {
                self.bytes.push(0);
            }
            if value {
                let idx = self.bytes.len() - 1;
                self.bytes[idx] |= 1 << (7 - (self.bit % 8));
            }
            self.bit += 1;
        }
        fn bits(&mut self, value: u64, count: usize) {
            for shift in (0..count).rev() {
                self.bit((value >> shift) & 1 != 0);
            }
        }
        /// BitShort in the selector-01 eight-bit form (values 1..=255).
        fn bit_short8(&mut self, v: u64) {
            self.bits(0b01, 2);
            self.bits(v, 8);
        }
        /// AC1018 inline byte string: BitShort length including the null
        /// terminator, then each byte as eight MSB-first bits.
        fn inline_str(&mut self, bytes: &[u8]) {
            self.bit_short8(bytes.len() as u64 + 1);
            for &b in bytes {
                self.bits(b as u64, 8);
            }
            self.bits(0, 8);
        }
        /// 2007+ trailing-stream UTF-16LE string: BitShort length, then each
        /// unit low byte first, eight MSB-first bits per byte.
        fn utf16_str(&mut self, s: &str) {
            let units: Vec<u16> = s.encode_utf16().collect();
            self.bit_short8(units.len() as u64);
            for u in units {
                self.bits((u & 0xff) as u64, 8);
                self.bits((u >> 8) as u64, 8);
            }
        }
        fn u16_le(&mut self, v: u16) {
            self.bits((v & 0xff) as u64, 8);
            self.bits((v >> 8) as u64, 8);
        }
        /// BitDouble in the selector-00 raw form.
        fn bit_double_raw(&mut self, v: f64) {
            self.bits(0b00, 2);
            self.raw_double(v);
        }
        /// Fixed-width little-endian double with no compressed selector.
        fn raw_double(&mut self, v: f64) {
            for &b in &v.to_le_bytes() {
                self.bits(b as u64, 8);
            }
        }
        /// BitDouble exactly zero: selector 10, two bits, nothing further.
        fn bit_double_zero(&mut self) {
            self.bits(0b10, 2);
        }
    }

    #[test]
    fn test_ac1018_inline_byte_strings_decode_properties() {
        // Synthetic AC1018 payload: a property name followed by its GBK value,
        // then a datamap marker — the exact adjacency the inline generation uses.
        let mut w = BitWriter::new();
        w.inline_str(b"PIPE_SYSTEM_NAME");
        w.inline_str(&[0xce, 0xdb, 0xcb, 0xae]); // 污水 in GBK
        w.inline_str(b"TDBXDATAMAP_BLOCK_BEGIN_");
        let payload = w.bytes.clone();

        let entries = scan_byte_strings(&payload);
        let texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
        assert!(
            texts.iter().any(|t| *t == "PIPE_SYSTEM_NAME"),
            "scan must recover the property name: {:?}",
            texts
        );
        assert!(
            texts.iter().any(|t| *t == "污水"),
            "scan must recover the GBK value: {:?}",
            texts
        );

        // Non-NUL-terminated byte sequence must be rejected by the TV invariant.
        let mut bad_w = BitWriter::new();
        let raw_no_nul = b"PIPE_SYSTEM_NAME";
        bad_w.bit_short8(raw_no_nul.len() as u64);
        for &b in raw_no_nul {
            bad_w.bits(b as u64, 8);
        }
        assert!(
            scan_byte_strings(&bad_w.bytes).is_empty(),
            "non-NUL-terminated inline TV bytes must not be decoded"
        );

        let decoded = decode_binary_payload(&payload);
        assert!(decoded.inline_generation);
        assert_eq!(
            decoded.properties.get("PIPE_SYSTEM_NAME").and_then(|v| v.as_deref()),
            Some("污水")
        );
    }

    #[test]
    fn test_ac1018_cipher_shaped_gbk_decodes_as_text_not_number() {
        // 喷淋 (c5 e7 c1 dc) satisfies the ciphertext shape — every byte ≥ 0xC0,
        // even length — but the pair-cipher only ever encodes decimal text, and
        // these bytes do not decode to digits. The discriminator must fall
        // through to GBK plaintext instead of producing cipher garbage.
        let bytes = [0xc5, 0xe7, 0xc1, 0xdc];
        assert_eq!(decode_byte_string(&bytes).as_deref(), Some("喷淋"));
    }

    #[test]
    fn test_byte_scan_without_model_vocabulary_stays_inert() {
        // Byte strings that carry none of the object model's own vocabulary
        // (no datamap marker, no upper-snake property name) must not flip a
        // payload into the inline generation: random binary otherwise invents
        // annotations that were never there.
        let mut w = BitWriter::new();
        w.inline_str(b"hello world");
        w.inline_str(&[0xc5, 0xe7, 0xc1, 0xdc]);
        let decoded = decode_binary_payload(&w.bytes);
        assert!(
            !decoded.inline_generation,
            "evidence gate must reject vocabulary-less byte strings"
        );
    }

    #[test]
    fn test_trailing_stream_generation_unaffected_by_byte_scan() {
        // Synthetic 2007+ payload: geometry-ish leading bits, then a genuine
        // UTF-16LE string stream, its u16le bit size, and the sentinel bit.
        let mut w = BitWriter::new();
        for _ in 0..40 {
            w.bit(false);
        }
        let stream_start_bit = w.bit;
        w.utf16_str("PIPE_SYSTEM_NAME");
        w.utf16_str("消防");
        let stream_end_bit = w.bit;
        let size = (stream_end_bit - stream_start_bit) as u16;
        w.u16_le(size);
        w.bit(true); // sentinel
        let decoded = decode_binary_payload(&w.bytes);
        assert!(
            !decoded.inline_generation,
            "a genuine trailing stream must not be replaced by the byte scan"
        );
        assert_eq!(
            decoded.properties.get("PIPE_SYSTEM_NAME").and_then(|v| v.as_deref()),
            Some("消防")
        );
    }

    #[test]
    fn test_compressed_bitdouble_raw_roundtrip_le() {
        // Raw doubles in the bitstream are little-endian byte order — the
        // regression pin for the byte-order confusion that once blinded scanning.
        let mut w = BitWriter::new();
        w.bits(0b00, 2); // raw selector
        for byte in 93233.542f64.to_le_bytes() {
            w.bits(byte as u64, 8);
        }
        let mut r = TchBitReader::new(&w.bytes, 0);
        let v = r.read_bit_double().expect("compressed double");
        assert!((v - 93233.542).abs() < 1e-6);
    }

    fn write_pipe_triple(w: &mut BitWriter, x: f64, y: f64, z: f64) {
        w.bit_double_raw(x);
        w.bit_double_raw(y);
        if z == 0.0 {
            w.bit_double_zero();
        } else {
            w.bit_double_raw(z);
        }
    }

    #[test]
    fn test_extract_pipe_run_vertex_chain_family() {
        // Family A: contiguous vertex triples, each ending exactly where the next
        // starts, Z consistently zero — an L-shaped orthogonal run.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 1000.0, 2000.0, 0.0);
        write_pipe_triple(&mut w, 5000.0, 2000.0, 0.0);
        write_pipe_triple(&mut w, 5000.0, 7000.0, 0.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        let run = extract_inline_pipe_run(&triples).expect("chain must decode");
        assert_eq!(
            run,
            vec![[1000.0, 2000.0], [5000.0, 2000.0], [5000.0, 7000.0]],
            "orthogonal chain vertices in order"
        );
    }

    #[test]
    fn test_extract_pipe_run_elevation_pair_family() {
        // Family B: start duplicated contiguously under z=0 then z=elevation,
        // end as a later isolated triple.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 1000.0, 2000.0, 0.0);
        write_pipe_triple(&mut w, 1000.0, 2000.0, 3000.0);
        // structural gap (any non-triple bits), then the end vertex
        w.bits(0xff, 8);
        write_pipe_triple(&mut w, 1000.0, 9000.0, 0.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        let run = extract_inline_pipe_run(&triples).expect("elevation pair must decode");
        assert_eq!(run.first().copied(), Some([1000.0, 2000.0]));
        assert_eq!(run.last().copied(), Some([1000.0, 9000.0]));
    }

    #[test]
    fn test_extract_pipe_run_rejects_unlinked_junk() {
        // Adversarial: triples present but never chain-adjacent and no duplicated
        // start — overlap noise must produce no pipe rather than a fake run.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 1000.0, 2000.0, 0.0);
        w.bits(0xa5, 8);
        w.bits(0x5a, 8);
        w.bits(0x33, 8);
        write_pipe_triple(&mut w, 4000.0, 5000.0, 0.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        assert!(
            extract_inline_pipe_run(&triples).is_none(),
            "unlinked triples must not fabricate a pipe run"
        );
    }

    #[test]
    fn test_extract_pipe_run_accepts_diagonal_chain() {
        // Genuine 45-degree runs: both ordinates change per link, elevation
        // consistent, no ordinate colliding with elevation values.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 30000.0, 40000.0, 0.0);
        write_pipe_triple(&mut w, 30100.0, 40100.0, 0.0);
        write_pipe_triple(&mut w, 30500.0, 40100.0, 0.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        let run = extract_inline_pipe_run(&triples).expect("diagonal chain must decode");
        assert_eq!(
            run,
            vec![[30000.0, 40000.0], [30100.0, 40100.0], [30500.0, 40100.0]],
            "diagonal then horizontal chain vertices in order"
        );
    }

    #[test]
    fn test_extract_pipe_run_rejects_rotated_elevation_window() {
        // Adversarial: a re-windowed artifact chain rotates the elevation into a
        // horizontal slot — vertex ordinate 3000.0 colliding with z=3000.0 is the
        // structural signature; the chain must be rejected even though its Z is
        // consistent and the bit-adjacency is contiguous.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 3000.0, 40000.0, 3000.0);
        write_pipe_triple(&mut w, 40000.0, 3000.0, 3000.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        assert!(
            extract_inline_pipe_run(&triples).is_none(),
            "rotated elevation windows must not decode as pipe vertices"
        );
    }

    #[test]
    fn test_extract_pipe_run_rejects_inconsistent_elevation_chain() {
        // Adversarial family-A forgery: contiguous triples whose Z re-windows a
        // genuine ordinate — inconsistent Z must disqualify the chain.
        let mut w = BitWriter::new();
        write_pipe_triple(&mut w, 1000.0, 2000.0, 3000.0);
        write_pipe_triple(&mut w, 5000.0, 2000.0, 1500.0);
        let payload = w.bytes.clone();

        let triples = scan_pipe_vertex_triples_before(&payload, (payload.len() * 8) as i64);
        assert!(
            extract_inline_pipe_run(&triples).is_none(),
            "inconsistent-elevation chain must not decode as a pipe"
        );
    }

    fn triple(start_bit: i64, end_bit: i64, x: f64, y: f64, z: f64) -> TchPointTriple {
        TchPointTriple {
            start_bit,
            end_bit,
            values: [x, y, z],
            height_after: None,
        }
    }

    #[test]
    fn test_extract_pipe_run_nan_elevation_does_not_panic() {
        // Scan noise can carry non-finite bit-doubles; extraction must reject
        // quietly instead of panicking in the elevation sort.
        let triples = vec![
            triple(0, 100, 30000.0, 40000.0, f64::NAN),
            triple(100, 200, 30100.0, 40000.0, f64::NAN),
        ];
        assert!(extract_inline_pipe_run(&triples).is_none());
    }

    #[test]
    fn test_extract_pipe_run_accepts_pipe_on_zero_axis() {
        // A rectilinear pipe lying on the x=0 axis with the compressed-zero
        // elevation: zero is the commonest genuine elevation, so it must never
        // count as collision evidence.
        let triples = vec![
            triple(0, 100, 0.0, 40000.0, 0.0),
            triple(100, 200, 0.0, 40100.0, 0.0),
        ];
        let run = extract_inline_pipe_run(&triples).expect("x=0 pipe must decode");
        assert_eq!(run, vec![[0.0, 40000.0], [0.0, 40100.0]]);
    }

    #[test]
    fn test_extract_pipe_run_accepts_gridline_ordinate_equal_to_elevation() {
        // Near the origin a gridline ordinate numerically equals a pipe
        // elevation (both exact multiples of a few hundred millimetres): a
        // rectilinear chain at x=3000 with z=3000 repeated across vertices is
        // genuine, and the diagonal-artifact gate must not reject it.
        let triples = vec![
            triple(0, 100, 3000.0, 40000.0, 3000.0),
            triple(100, 200, 3000.0, 40100.0, 3000.0),
        ];
        let run = extract_inline_pipe_run(&triples)
            .expect("rectilinear pipe colliding with its own elevation must decode");
        assert_eq!(run, vec![[3000.0, 40000.0], [3000.0, 40100.0]]);
    }

    #[test]
    fn test_scan_outline_polygon_recovers_rectangle() {
        // TchPolygon outline: flags byte, count byte, per vertex raw X, raw Y,
        // compressed bulge (zero for straight corners).
        let mut w = BitWriter::new();
        w.bits(0, 8); // flags
        w.bits(4, 8); // count
        for (x, y) in [
            (1000.0f64, 2000.0f64),
            (3000.0, 2000.0),
            (3000.0, 5000.0),
            (1000.0, 5000.0),
        ] {
            w.raw_double(x);
            w.raw_double(y);
            w.bit_double_zero();
        }
        let payload = w.bytes.clone();

        let outline = scan_outline_polygon(&payload).expect("rectangle must decode");
        assert_eq!(outline.vertices.len(), 4);
        assert!((outline.vertices[0].x - 1000.0).abs() < 1e-9);
        assert!((outline.vertices[2].y - 5000.0).abs() < 1e-9);
    }

    #[test]
    fn test_scan_outline_polygon_rejects_random_bytes() {
        // Adversarial: pseudo-random stream must not yield a polygon hit.
        let payload: Vec<u8> = (0..256u32).map(|i| (i * 37 + 11) as u8 ^ (i >> 1) as u8).collect();
        assert!(
            scan_outline_polygon(&payload).is_none(),
            "random bytes must not fabricate an outline"
        );
    }


    #[test]
    fn test_tessellate_outline_expands_round_section_arcs() {
        // Round column: two vertices with opposite semicircle bulges close into
        // a circle of radius 100 centred at (100, 0).
        let outline = TchOutline {
            flags: 0,
            bit_offset: 0,
            vertices: vec![
                TchOutlineVertex { x: 0.0, y: 0.0, bulge: 1.0 },
                TchOutlineVertex { x: 200.0, y: 0.0, bulge: 1.0 },
            ],
        };
        let pts = tessellate_outline(&outline, 32);
        assert!(pts.len() > 8, "arcs must subdivide: {}", pts.len());
        for p in &pts {
            let r = ((p[0] - 100.0).powi(2) + p[1].powi(2)).sqrt();
            assert!(
                (r - 100.0).abs() < 1.0,
                "point {:?} must lie on the circle radius 100 (r={})",
                p,
                r
            );
        }
    }

    #[test]
    fn test_tessellate_outline_straight_rectangle_passthrough() {
        let outline = TchOutline {
            flags: 0,
            bit_offset: 0,
            vertices: vec![
                TchOutlineVertex { x: 0.0, y: 0.0, bulge: 0.0 },
                TchOutlineVertex { x: 100.0, y: 0.0, bulge: 0.0 },
                TchOutlineVertex { x: 100.0, y: 100.0, bulge: 0.0 },
                TchOutlineVertex { x: 0.0, y: 100.0, bulge: 0.0 },
            ],
        };
        let pts = tessellate_outline(&outline, 16);
        assert_eq!(pts.len(), 4, "straight edges add no vertices");
    }


    #[test]
    fn test_tessellate_outline_non_semicircle_arc_geometry() {
        // Adversarial regression: bulge 0.5 from (0,0) to (200,0). theta =
        // 4*atan(0.5) ≈ 1.855 rad, radius = 100/sin(theta/2), centre on the
        // LEFT of the +x chord (positive y), so the arc itself dips BELOW the
        // chord for this counterclockwise sweep.
        let outline = TchOutline {
            flags: 0,
            bit_offset: 0,
            vertices: vec![
                TchOutlineVertex { x: 0.0, y: 0.0, bulge: 0.5 },
                TchOutlineVertex { x: 200.0, y: 0.0, bulge: 0.0 },
            ],
        };
        let pts = tessellate_outline(&outline, 64);
        let theta = 4.0 * 0.5f64.atan();
        let radius = 100.0 / (theta / 2.0).sin();
        let h = radius * (theta / 2.0).cos();
        let (cx, cy) = (100.0, h);
        // every sample must lie on the true circle centred left of the chord
        for p in &pts {
            let r = ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt();
            assert!(
                (r - radius).abs() < 1e-6,
                "point {:?} off true circle: r={} want {}",
                p,
                r,
                radius
            );
        }
        // interior samples must dip below the chord (CCW positive bulge)
        let min_y = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        assert!(min_y < -1.0, "positive-bulge arc must sag below chord, min_y={}", min_y);
        // and the sagitta depth matches bulge geometry: sag = |b| * chord / 2
        let sagitta = 0.5 * 200.0 / 2.0;
        assert!(
            (min_y.abs() - sagitta).abs() < 2.0,
            "sagitta mismatch: {} vs {}",
            min_y.abs(),
            sagitta
        );
    }

    #[test]
    fn test_tessellate_outline_ultra_shallow_bulge_1e_8_precision() {
        // Adversarial B3 regression: at bulge = 1e-8 and large world offset, naive
        // `cy + radius * sin(a)` suffers catastrophic cancellation (`radius ~= 5e9`).
        // Chord-frame stabilization keeps sagitta accurate to sub-nanometer precision.
        let ox = 1_000_000.0;
        let oy = 2_000_000.0;
        let chord = 200.0;
        for bulge in [1e-8_f64, -1e-8_f64] {
            let outline = TchOutline {
                flags: 0,
                bit_offset: 0,
                vertices: vec![
                    TchOutlineVertex { x: ox, y: oy, bulge },
                    TchOutlineVertex { x: ox + chord, y: oy, bulge: 0.0 },
                ],
            };
            let pts = tessellate_outline(&outline, 64);
            assert_eq!(pts.len(), 3, "min=2 divisions emits start, midpoint, end");
            let mid = pts[1];
            let expected_dy = -bulge * chord * 0.5;
            assert!(
                (mid[0] - (ox + chord * 0.5)).abs() < 1e-9,
                "midpoint x drift for bulge={bulge}: got {}",
                mid[0]
            );
            assert!(
                ((mid[1] - oy) - expected_dy).abs() < 1e-10,
                "midpoint sagitta cancellation for bulge={bulge}: got {}, want {expected_dy}",
                mid[1] - oy
            );
        }
    }

    impl BitWriter {
        /// Canonical BitDouble: 01 for 1.0, 10 for 0.0, otherwise 00 + raw.
        fn bit_double(&mut self, v: f64) {
            if v == 1.0 {
                self.bits(0b01, 2);
            } else if v == 0.0 {
                self.bits(0b10, 2);
            } else {
                self.bit_double_raw(v);
            }
        }
        /// BitLong in the selector-01 eight-bit form.
        fn bit_long8(&mut self, n: u8) {
            self.bits(0b01, 2);
            self.bits(n as u64, 8);
        }
        /// BitLong exactly zero: selector 10.
        fn bit_long_zero(&mut self) {
            self.bits(0b10, 2);
        }
    }

    /// Synthetic stream-generation TCH_DIMENSION2 payload description. All
    /// values are synthetic.
    #[derive(Clone)]
    struct Dim2StreamSpec {
        prefix_bits: usize,
        prefix_fill: bool,
        /// Object scale and whether the long (32-bit) suffix pattern follows it.
        scale: Option<(f64, bool)>,
        anchor: [f64; 2],
        direction: f64,
        f5: f64,
        segments: Vec<f64>,
        count_override: Option<u8>,
        z_selector_11: bool,
        bl_selector_11: bool,
        trailer: Vec<bool>,
    }

    impl Default for Dim2StreamSpec {
        fn default() -> Self {
            Dim2StreamSpec {
                prefix_bits: 255,
                prefix_fill: false,
                scale: Some((50.0, true)),
                anchor: [123456.75, 98765.25],
                direction: std::f64::consts::FRAC_PI_2,
                f5: 7.5,
                segments: vec![1200.0, 2400.0, 3600.0],
                count_override: None,
                z_selector_11: false,
                bl_selector_11: false,
                trailer: vec![false; 12],
            }
        }
    }

    /// Append the trailing UTF-16 string stream observed in this generation,
    /// its u16le bit size and the sentinel bit. Returns the stream start bit.
    fn append_dimension2_stream_tail(w: &mut BitWriter) -> i64 {
        let start = w.bit;
        for s in [
            "TDBXDATAMAP_BLOCK_BEGIN_",
            "T20d3",
            "TDBXDATAMAP_BLOCK_END_",
            "{00000000-0000-0000-0000-000000000000}",
        ] {
            w.utf16_str(s);
        }
        let end = w.bit;
        w.u16_le((end - start) as u16);
        w.bit(true); // sentinel
        start as i64
    }

    /// Write the field sequence [x, y, z, dir, F5, BL n, n x segment] (with
    /// the spec's corruption switches) and return (anchor_bit, end_bit).
    fn write_dimension2_stream_fields(w: &mut BitWriter, spec: &Dim2StreamSpec) -> (i64, i64) {
        let anchor_bit = w.bit as i64;
        w.bit_double(spec.anchor[0]);
        w.bit_double(spec.anchor[1]);
        if spec.z_selector_11 {
            w.bits(0b11, 2);
        } else {
            w.bit_double(0.0);
        }
        w.bit_double(spec.direction);
        w.bit_double(spec.f5);
        if spec.bl_selector_11 {
            w.bits(0b11, 2);
            w.bits(0, 8);
        } else {
            match spec.count_override.unwrap_or(spec.segments.len() as u8) {
                0 => w.bit_long_zero(),
                n => w.bit_long8(n),
            }
        }
        for &segment in &spec.segments {
            w.bit_double(segment);
        }
        (anchor_bit, w.bit as i64)
    }

    /// Returns (payload, anchor_bit, end_bit, stream_start_bit).
    fn write_dimension2_stream_payload(spec: &Dim2StreamSpec) -> (Vec<u8>, i64, i64, i64) {
        let mut w = BitWriter::new();
        for _ in 0..spec.prefix_bits {
            w.bit(spec.prefix_fill);
        }
        if let Some((scale, long_suffix)) = spec.scale {
            w.bit_double(scale);
            // Format constants written literally so the tests pin them.
            if long_suffix {
                w.bits(0x8024_1501, 32);
            } else {
                w.bits(0x8_0201, 20);
            }
        }
        let (anchor_bit, end_bit) = write_dimension2_stream_fields(&mut w, spec);
        for &b in &spec.trailer {
            w.bit(b);
        }
        let stream_start_bit = append_dimension2_stream_tail(&mut w);
        (w.bytes, anchor_bit, end_bit, stream_start_bit)
    }

    fn decode_dimension2_spec(
        spec: &Dim2StreamSpec,
    ) -> (Result<TchDimension2StreamRun, Dimension2StreamFailure>, i64, i64) {
        let (data, anchor_bit, end_bit, stream_start_bit) = write_dimension2_stream_payload(spec);
        (extract_dimension2_run_stream(&data, stream_start_bit), anchor_bit, end_bit)
    }

    #[test]
    fn test_dimension2_stream_exact_decode() {
        let spec = Dim2StreamSpec::default();
        let (data, anchor_bit, end_bit, stream_start_bit) = write_dimension2_stream_payload(&spec);
        // The builder's stream is the one the production locator finds.
        assert_eq!(read_string_stream(&data).map(|s| s.start_bit), Some(stream_start_bit));
        let run = extract_dimension2_run_stream(&data, stream_start_bit).expect("default run must decode");
        assert_eq!(anchor_bit, 255 + 66 + 32);
        assert_eq!(run.anchor_bit, anchor_bit);
        assert_eq!(run.end_bit, end_bit);
        assert_eq!(run.anchor, [123456.75, 98765.25]);
        assert_eq!(run.direction, std::f64::consts::FRAC_PI_2);
        assert_eq!(run.dimline_offset_paper, 7.5);
        assert_eq!(run.segments, vec![1200.0, 2400.0, 3600.0]);
        assert_eq!(run.object_scale, Some(50.0));
    }

    #[test]
    fn test_dimension2_stream_drifting_anchor() {
        let mut runs = Vec::new();
        for prefix_bits in [255usize, 263, 461] {
            let spec = Dim2StreamSpec {
                prefix_bits,
                direction: 0.0,
                ..Dim2StreamSpec::default()
            };
            let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
            let run = result.expect("drifted run must decode");
            assert_eq!(anchor_bit, prefix_bits as i64 + 66 + 32);
            assert_eq!(run.anchor_bit, anchor_bit);
            assert_eq!(run.end_bit, end_bit);
            runs.push(run);
        }
        let width = runs[0].end_bit - runs[0].anchor_bit;
        let strip = |r: &TchDimension2StreamRun| TchDimension2StreamRun {
            anchor_bit: 0,
            end_bit: 0,
            ..r.clone()
        };
        for run in &runs {
            assert_eq!(run.end_bit - run.anchor_bit, width);
            assert_eq!(strip(run), strip(&runs[0]));
        }
        assert_eq!(runs[0].direction, 0.0);
        assert_eq!(runs[0].segments, vec![1200.0, 2400.0, 3600.0]);
    }

    #[test]
    fn test_dimension2_stream_t7_raw_near_zero_direction() {
        // TZArch V7.0 horizontal chain: direction is a raw double carrying
        // floating-point residue around zero, and the segment count is a
        // compressed BitLong. The earlier strict gate rejects it; the T7
        // fallback normalizes the residue to exact 0.0 and reads the chain.
        let mut w = BitWriter::new();
        for _ in 0..263 {
            w.bit(false);
        }
        w.bit_double_raw(429847.09233744635);
        w.bit_double_raw(198343.54028467505);
        w.bit_double_zero();
        w.bit_double_raw(1.5522909482759894e-12);
        w.bit_double_raw(10.0);
        w.bit_long8(4);
        for _ in 0..4 {
            w.bit_double_raw(300.0);
        }
        let stream_start_bit = append_dimension2_stream_tail(&mut w);
        let data = w.bytes;
        assert!(extract_dimension2_run_stream(&data, stream_start_bit).is_err());
        let run = extract_dimension2_run_t7(&data, stream_start_bit).expect("T7 run must decode");
        assert_eq!(run.anchor_bit, 263);
        assert_eq!(run.direction, 0.0);
        assert!((run.anchor[0] - 429847.09233744635).abs() < 1e-6);
        assert!((run.anchor[1] - 198343.54028467505).abs() < 1e-6);
        assert!((run.dimline_offset_paper - 10.0).abs() < 1e-6);
        assert_eq!(run.segments.len(), 4);
        assert!(run.segments.iter().all(|s| (s - 300.0).abs() < 1e-5));
    }

    /// One T7.0 chain `[x, y, z=0, raw direction, offset, 01+count, raw segments]`.
    fn write_t7_chain(w: &mut BitWriter, anchor: [f64; 2], direction_raw: f64, segments: &[f64]) {
        w.bit_double_raw(anchor[0]);
        w.bit_double_raw(anchor[1]);
        w.bit_double_zero();
        w.bit_double_raw(direction_raw);
        w.bit_double_raw(10.0);
        w.bit_long8(segments.len() as u8);
        for seg in segments {
            w.bit_double_raw(*seg);
        }
    }

    fn t7_single_chain_payload(direction_raw: f64) -> (Vec<u8>, i64) {
        let mut w = BitWriter::new();
        for _ in 0..263 {
            w.bit(false);
        }
        write_t7_chain(&mut w, [429847.09233744635, 198343.54028467505], direction_raw, &[300.0; 4]);
        let stream_start_bit = append_dimension2_stream_tail(&mut w);
        (w.bytes, stream_start_bit)
    }

    #[test]
    fn test_dimension2_stream_t7_direction_residue_window() {
        // Inside the bounded residue window (either sign): normalized to exact 0.0.
        for residue in [1.5522909482759894e-12, -1.5522909482759894e-12, 1e-15, 1e-9] {
            let (data, stream_start_bit) = t7_single_chain_payload(residue);
            let run = extract_dimension2_run_t7(&data, stream_start_bit)
                .unwrap_or_else(|e| panic!("residue {residue:e} must decode: {e:?}"));
            assert_eq!(run.anchor_bit, 263, "residue {residue:e}");
            assert_eq!(run.direction, 0.0);
            assert_eq!(run.segments.len(), 4);
        }
        // Raw exact zero, signed zero and subnormals come from misaligned windows over zero
        // bits; magnitudes between the residue window and the strict raw floor are neither a
        // residue nor an angle. None of them may yield the genuine window as a run.
        for bad in [0.0, -0.0, 1e-310, -4.9e-324, f64::MIN_POSITIVE / 2.0, 1e-16, 1e-8, 5e-7] {
            let (data, stream_start_bit) = t7_single_chain_payload(bad);
            let result = extract_dimension2_run_t7(&data, stream_start_bit);
            assert!(
                !matches!(&result, Ok(run) if run.anchor_bit == 263),
                "raw direction {bad:e} must not be read as a T7 residue: {result:?}"
            );
        }
        // A genuine raw angle above the strict floor still decodes unchanged.
        let (data, stream_start_bit) = t7_single_chain_payload(std::f64::consts::FRAC_PI_2);
        let run = extract_dimension2_run_t7(&data, stream_start_bit).expect("raw right angle");
        assert_eq!(run.direction, std::f64::consts::FRAC_PI_2);
    }

    #[test]
    fn test_dimension2_stream_t7_two_chains_ambiguous() {
        // Two disjoint T7 chains: T7 shares the strict reader's cluster selection, so it
        // reports Ambiguous instead of silently picking the longer or later chain.
        let mut w = BitWriter::new();
        for _ in 0..263 {
            w.bit(false);
        }
        write_t7_chain(&mut w, [429847.09233744635, 198343.54028467505], 1.5522909482759894e-12, &[300.0; 4]);
        for _ in 0..12 {
            w.bit(false);
        }
        write_t7_chain(&mut w, [55555.5, 44444.25], 1.5522909482759894e-12, &[1200.0; 6]);
        for _ in 0..12 {
            w.bit(false);
        }
        let stream_start_bit = append_dimension2_stream_tail(&mut w);
        assert!(extract_dimension2_run_stream(&w.bytes, stream_start_bit).is_err());
        assert_eq!(
            extract_dimension2_run_t7(&w.bytes, stream_start_bit),
            Err(Dimension2StreamFailure::Ambiguous)
        );
    }

    #[test]
    fn test_dimension2_stream_compressed_unit_segment() {
        let spec = Dim2StreamSpec {
            segments: vec![1200.0, 1.0, 3600.0],
            ..Dim2StreamSpec::default()
        };
        let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
        let run = result.expect("compressed 1.0 segment must decode");
        assert_eq!(run.segments, vec![1200.0, 1.0, 3600.0]);
        assert_eq!((run.anchor_bit, run.end_bit), (anchor_bit, end_bit));
    }

    #[test]
    fn test_dimension2_stream_origin_anchor() {
        // x exactly 0.0 is written compressed (selector 10); with and without
        // a scale field ahead of it, over zero and one fill.
        for scale in [None, Some((50.0, true))] {
            for prefix_fill in [false, true] {
                let spec = Dim2StreamSpec {
                    prefix_fill,
                    scale,
                    anchor: [0.0, 98765.25],
                    direction: 0.0,
                    ..Dim2StreamSpec::default()
                };
                let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
                let run = result.unwrap_or_else(|e| {
                    panic!("origin anchor must decode (scale {scale:?}, fill {prefix_fill}): {e:?}")
                });
                assert_eq!(run.anchor[0], 0.0);
                assert_eq!(run.anchor[1], 98765.25);
                assert_eq!(run.anchor_bit, anchor_bit);
                assert_eq!(run.end_bit, end_bit);
                assert_eq!(run.segments, vec![1200.0, 2400.0, 3600.0]);
            }
        }
    }

    #[test]
    fn test_dimension2_stream_origin_anchor_shadow_rejected() {
        // A compressed-zero x right after the scale suffix: windows reading
        // the suffix bits as a raw near-zero ordinate must not form a second
        // cluster (the raw-min-abs floor guards this).
        for long_suffix in [true, false] {
            let spec = Dim2StreamSpec {
                scale: Some((50.0, long_suffix)),
                anchor: [0.0, 98765.25],
                ..Dim2StreamSpec::default()
            };
            let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
            let run = result.unwrap_or_else(|e| panic!("long suffix {long_suffix}: {e:?}"));
            assert_eq!(run.anchor_bit, anchor_bit);
            assert_eq!(run.end_bit, end_bit);
            assert_eq!(run.anchor, [0.0, 98765.25]);
            assert_eq!(run.object_scale, Some(50.0));
            assert_eq!(run.object_scale_source, Some(Dimension2ScaleSource::Raw));
        }
    }

    #[test]
    fn test_dimension2_stream_two_chains_ambiguous() {
        let second_spec = Dim2StreamSpec {
            anchor: [55555.5, 44444.25],
            ..Dim2StreamSpec::default()
        };
        let mut second = BitWriter::new();
        let (second_anchor, _) = write_dimension2_stream_fields(&mut second, &second_spec);
        assert_eq!(second_anchor, 0);
        let mut trailer = vec![false; 12];
        for idx in 0..second.bit {
            trailer.push(second.bytes[idx / 8] & (0x80 >> (idx % 8)) != 0);
        }
        trailer.extend(std::iter::repeat(false).take(12));
        let spec = Dim2StreamSpec {
            trailer,
            ..Dim2StreamSpec::default()
        };
        let (result, _, _) = decode_dimension2_spec(&spec);
        assert_eq!(result, Err(Dimension2StreamFailure::Ambiguous));
        assert_eq!(result.unwrap_err().reason(), "ambiguous");
    }

    #[test]
    fn test_dimension2_stream_count_failures() {
        let zero_count = Dim2StreamSpec {
            count_override: Some(0),
            ..Dim2StreamSpec::default()
        };
        let short_run = Dim2StreamSpec {
            count_override: Some(3),
            segments: vec![1200.0, 2400.0],
            trailer: Vec::new(),
            ..Dim2StreamSpec::default()
        };
        for spec in [zero_count, short_run] {
            let (result, _, _) = decode_dimension2_spec(&spec);
            assert_eq!(result, Err(Dimension2StreamFailure::NotFound));
            assert_eq!(result.unwrap_err().reason(), "not_found");
        }
    }

    #[test]
    fn test_dimension2_stream_rejects_selector_11() {
        let z_bad = Dim2StreamSpec {
            z_selector_11: true,
            ..Dim2StreamSpec::default()
        };
        let bl_bad = Dim2StreamSpec {
            bl_selector_11: true,
            ..Dim2StreamSpec::default()
        };
        for spec in [z_bad, bl_bad] {
            let (result, _, _) = decode_dimension2_spec(&spec);
            assert_eq!(result, Err(Dimension2StreamFailure::NotFound));
        }
        // Unit check: strict readers reject selector 11, the legacy reader
        // keeps reading it as 0.0.
        let data = [0b1100_0000u8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(TchBitReader::new(&data, 0).read_bit_double_strict(), None);
        assert_eq!(TchBitReader::new(&data, 0).read_bit_long(), None);
        assert_eq!(TchBitReader::new(&data, 0).read_bit_double(), Some(0.0));
    }

    #[test]
    fn test_read_bit_long_forms() {
        // Selector 00: 32-bit little-endian signed, low byte first.
        let mut w = BitWriter::new();
        w.bits(0b00, 2);
        for byte in (-70000i32).to_le_bytes() {
            w.bits(byte as u64, 8);
        }
        w.bit_long8(200);
        w.bit_long_zero();
        let mut r = TchBitReader::new(&w.bytes, 0);
        assert_eq!(r.read_bit_long(), Some(-70000));
        assert_eq!(r.read_bit_long(), Some(200));
        assert_eq!(r.read_bit_long(), Some(0));
        assert_eq!(r.position, 34 + 10 + 2);
    }

    #[test]
    fn test_dimension2_stream_long_structured_trailer() {
        let mut trailer = Vec::with_capacity(2250);
        for _ in 0..1125 {
            trailer.push(true);
            trailer.push(false);
        }
        let spec = Dim2StreamSpec {
            trailer,
            ..Dim2StreamSpec::default()
        };
        let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
        let run = result.expect("run before a long structured trailer must decode");
        assert_eq!(run.anchor_bit, anchor_bit);
        assert_eq!(run.end_bit, end_bit);
        assert_eq!(run.anchor, [123456.75, 98765.25]);
        assert_eq!(run.direction, std::f64::consts::FRAC_PI_2);
        assert_eq!(run.segments, vec![1200.0, 2400.0, 3600.0]);
        assert_eq!(run.object_scale, Some(50.0));
    }

    fn xorshift64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    #[test]
    fn test_dimension2_stream_random_payload_false_positive_rate() {
        // Pre-registered bound: at most 1% of random payloads may produce a
        // structural candidate.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let (mut ok_count, mut ambiguous_count, mut not_found_count) = (0usize, 0usize, 0usize);
        let (mut t7_ok, mut t7_ambiguous, mut t7_not_found) = (0usize, 0usize, 0usize);
        for _ in 0..10_000 {
            let mut w = BitWriter::new();
            for _ in 0..12 {
                w.bits(xorshift64(&mut state), 64);
            }
            w.bits(xorshift64(&mut state) >> 32, 32);
            assert_eq!(w.bit, 800);
            let stream_start_bit = append_dimension2_stream_tail(&mut w);
            match extract_dimension2_run_stream(&w.bytes, stream_start_bit) {
                Ok(_) => ok_count += 1,
                Err(Dimension2StreamFailure::Ambiguous) => ambiguous_count += 1,
                Err(Dimension2StreamFailure::NotFound) => not_found_count += 1,
            }
            match extract_dimension2_run_t7(&w.bytes, stream_start_bit) {
                Ok(_) => t7_ok += 1,
                Err(Dimension2StreamFailure::Ambiguous) => t7_ambiguous += 1,
                Err(Dimension2StreamFailure::NotFound) => t7_not_found += 1,
            }
        }
        println!(
            "random payloads: ok={ok_count} ambiguous={ambiguous_count} not_found={not_found_count}"
        );
        println!("random payloads (T7): ok={t7_ok} ambiguous={t7_ambiguous} not_found={t7_not_found}");
        assert_eq!(ok_count + ambiguous_count + not_found_count, 10_000);
        assert!(ok_count * 100 <= 10_000, "false-positive Ok rate too high: {ok_count}/10000");
        // The same pre-registered bound holds for the relaxed T7.0 reader.
        assert_eq!(t7_ok + t7_ambiguous + t7_not_found, 10_000);
        assert!(t7_ok * 100 <= 10_000, "T7 false-positive Ok rate too high: {t7_ok}/10000");
    }

    #[test]
    fn test_dimension2_stream_metamorphic() {
        use std::f64::consts::{FRAC_PI_2, PI};
        let base = Dim2StreamSpec::default();
        let variants = [
            Dim2StreamSpec {
                anchor: [base.anchor[0] + 12345.5, base.anchor[1] - 6789.25],
                ..base.clone()
            },
            Dim2StreamSpec {
                segments: base.segments.iter().map(|s| s * 2.0).collect(),
                ..base.clone()
            },
            Dim2StreamSpec {
                segments: base.segments.iter().map(|s| s * 0.5).collect(),
                ..base.clone()
            },
            Dim2StreamSpec {
                direction: FRAC_PI_2 + PI / 6.0,
                ..base.clone()
            },
            Dim2StreamSpec {
                direction: FRAC_PI_2 + FRAC_PI_2,
                ..base.clone()
            },
        ];
        for spec in &variants {
            let (result, anchor_bit, end_bit) = decode_dimension2_spec(spec);
            let run = result.expect("transformed run must decode");
            assert_eq!(
                run,
                TchDimension2StreamRun {
                    anchor_bit,
                    end_bit,
                    anchor: spec.anchor,
                    direction: spec.direction,
                    dimline_offset_paper: spec.f5,
                    segments: spec.segments.clone(),
                    object_scale: Some(50.0),
                    object_scale_source: Some(Dimension2ScaleSource::Raw),
                }
            );
        }
    }

    #[test]
    fn test_dimension2_stream_segment_max_rejected() {
        for segments in [vec![3e8], vec![1200.0, 3e8, 3600.0]] {
            for prefix_fill in [false, true] {
                let spec = Dim2StreamSpec {
                    prefix_fill,
                    segments: segments.clone(),
                    ..Dim2StreamSpec::default()
                };
                let (result, _, _) = decode_dimension2_spec(&spec);
                assert_eq!(
                    result,
                    Err(Dimension2StreamFailure::NotFound),
                    "segments {segments:?}, fill {prefix_fill}"
                );
            }
        }
    }

    #[test]
    fn test_select_dimension2_span_rules() {
        assert_eq!(select_dimension2_span(&[]), Err(Dimension2StreamFailure::NotFound));
        // Tie on the greatest end bit inside one cluster.
        assert_eq!(
            select_dimension2_span(&[(10, 100), (20, 100)]),
            Err(Dimension2StreamFailure::Ambiguous)
        );
        // One cluster with a strict greatest end bit.
        assert_eq!(select_dimension2_span(&[(10, 90), (20, 120), (30, 100)]), Ok((20, 120)));
        // Two disjoint clusters.
        assert_eq!(
            select_dimension2_span(&[(10, 50), (60, 120)]),
            Err(Dimension2StreamFailure::Ambiguous)
        );
    }

    #[test]
    fn test_dimension2_stream_locked_compressed_rules() {
        // A compressed 1.0 is never an anchor ordinate; a compressed 0.0 is
        // never a measurement.
        assert_eq!(dimension2_stream_coord((1.0, 1)), None);
        assert_eq!(dimension2_stream_segment((0.0, 2)), None);
        for prefix_fill in [false, true] {
            let unit_x = Dim2StreamSpec {
                prefix_fill,
                anchor: [1.0, 98765.25],
                ..Dim2StreamSpec::default()
            };
            let zero_segment = Dim2StreamSpec {
                prefix_fill,
                segments: vec![1200.0, 0.0, 3600.0],
                ..Dim2StreamSpec::default()
            };
            for spec in [unit_x, zero_segment] {
                let (result, anchor_bit, _) = decode_dimension2_spec(&spec);
                assert!(
                    !matches!(result, Ok(ref run) if run.anchor_bit == anchor_bit),
                    "fill {prefix_fill}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn test_dimension2_stream_direction_gate() {
        use std::f64::consts::FRAC_PI_2;
        assert_eq!(dimension2_stream_direction((0.0, 2)), Some(0.0));
        assert_eq!(dimension2_stream_direction((1.0, 1)), Some(1.0));
        assert_eq!(dimension2_stream_direction((0.0, 0)), None);
        assert_eq!(dimension2_stream_direction((1e-9, 0)), None);
        assert_eq!(dimension2_stream_direction((FRAC_PI_2, 0)), Some(FRAC_PI_2));
        assert_eq!(dimension2_stream_direction((30.0, 0)), None);
        assert_eq!(dimension2_stream_direction((f64::NAN, 0)), None);
    }

    #[test]
    fn test_dimension2_stream_misaligned_trailer_rejected() {
        // Trailer that a window starting at the second-to-last segment reads
        // as [z = raw 0.0, dir = compressed 0.0, F5 = compressed 0.0, n = 1,
        // segment 500.0]; that window ends after the genuine run. A raw z is
        // a misaligned read, so only the genuine span may remain.
        let mut scratch = BitWriter::new();
        scratch.bit_double_raw(0.0);
        scratch.bits(0b10, 2);
        scratch.bits(0b10, 2);
        scratch.bit_long8(1);
        scratch.bit_double_raw(500.0);
        scratch.bits(0, 12);
        let mut trailer = Vec::with_capacity(scratch.bit);
        for idx in 0..scratch.bit {
            trailer.push(scratch.bytes[idx / 8] & (0x80 >> (idx % 8)) != 0);
        }
        for prefix_fill in [false, true] {
            let spec = Dim2StreamSpec {
                prefix_fill,
                trailer: trailer.clone(),
                ..Dim2StreamSpec::default()
            };
            let (data, anchor_bit, end_bit, stream_start_bit) = write_dimension2_stream_payload(&spec);
            let misaligned_bit = end_bit - 2 * 66;
            assert!(read_dimension2_stream_fields(&data, misaligned_bit, None).is_none());
            let run = extract_dimension2_run_stream(&data, stream_start_bit)
                .unwrap_or_else(|e| panic!("fill {prefix_fill}: {e:?}"));
            assert_eq!(run.anchor_bit, anchor_bit);
            assert_eq!(run.end_bit, end_bit);
        }
    }

    #[test]
    fn test_dimension2_stream_f5_magnitude_rejected() {
        for f5 in [2e8, -1e8, 1e308] {
            for prefix_fill in [false, true] {
                let spec = Dim2StreamSpec {
                    prefix_fill,
                    f5,
                    ..Dim2StreamSpec::default()
                };
                let (result, _, _) = decode_dimension2_spec(&spec);
                assert_eq!(
                    result,
                    Err(Dimension2StreamFailure::NotFound),
                    "f5 {f5}, fill {prefix_fill}"
                );
            }
        }
        let spec = Dim2StreamSpec {
            f5: 5e6,
            ..Dim2StreamSpec::default()
        };
        let (result, anchor_bit, end_bit) = decode_dimension2_spec(&spec);
        let run = result.expect("in-range F5 must decode");
        assert_eq!((run.anchor_bit, run.end_bit), (anchor_bit, end_bit));
        assert_eq!(run.dimline_offset_paper, 5e6);
    }

    #[test]
    fn test_dimension2_object_scale_resolution() {
        let scale_of = |scale: Option<(f64, bool)>| {
            let spec = Dim2StreamSpec {
                scale,
                ..Dim2StreamSpec::default()
            };
            let (data, anchor_bit, _, _) = write_dimension2_stream_payload(&spec);
            resolve_dimension2_object_scale(&data, anchor_bit)
        };
        assert_eq!(scale_of(Some((50.0, true))), Some((50.0, Dimension2ScaleSource::Raw)));
        assert_eq!(scale_of(Some((50.0, false))), Some((50.0, Dimension2ScaleSource::Raw)));
        assert_eq!(scale_of(Some((30.0, true))), Some((30.0, Dimension2ScaleSource::Raw)));
        // 1.0 is written compressed (selector 01) over the zero prefix.
        assert_eq!(scale_of(Some((1.0, true))), Some((1.0, Dimension2ScaleSource::Compressed)));
        // Out of the standard series: an unverified scale degrades.
        assert_eq!(scale_of(Some((0.2, true))), None);
        assert_eq!(scale_of(None), None);
        assert_eq!(scale_of(Some((-5.0, true))), None);
        // 1e12 ends in byte 0x42 (low bits 10): neither reading is valid.
        assert_eq!(scale_of(Some((1e12, true))), None);
        assert_eq!(scale_of(Some((1e-4, true))), None);
        // Documented alias, kept: an out-of-series raw value whose last byte
        // ends in bits 01 (1e9 ends in 0x41, 2e5 ends in 0x41) reads as the
        // compressed 1.0 and stays auditable through the Compressed source.
        assert_eq!(scale_of(Some((1e9, true))), Some((1.0, Dimension2ScaleSource::Compressed)));
        assert_eq!(scale_of(Some((2e5, true))), Some((1.0, Dimension2ScaleSource::Compressed)));
        for &s in DIMENSION2_STANDARD_SCALES {
            let source = if s == 1.0 {
                Dimension2ScaleSource::Compressed
            } else {
                Dimension2ScaleSource::Raw
            };
            assert_eq!(scale_of(Some((s, true))), Some((s, source)), "series member {s}");
        }
    }

    #[test]
    fn test_dimension2_dimline_offset_reasons() {
        let run = |f5: f64, object_scale: Option<f64>| TchDimension2StreamRun {
            anchor_bit: 0,
            end_bit: 0,
            anchor: [1000.5, 2000.25],
            direction: 0.0,
            dimline_offset_paper: f5,
            segments: vec![1200.0],
            object_scale,
            object_scale_source: object_scale.map(|_| Dimension2ScaleSource::Raw),
        };
        assert_eq!(run(6.0, Some(50.0)).dimline_offset(), Ok(300.0));
        assert_eq!(run(6.0, None).dimline_offset(), Err("object_scale_unresolved"));
        assert_eq!(run(5e6, Some(100.0)).dimline_offset(), Err("dimline_offset_out_of_range"));
        // Boundary: |offset| == DIMENSION2_COORD_MAX_ABS rejects.
        assert_eq!(run(1e6, Some(100.0)).dimline_offset(), Err("dimline_offset_out_of_range"));
        assert_eq!(run(-4.5, Some(100.0)).dimline_offset(), Ok(-450.0));
    }

    #[test]
    fn test_trailing_stream_generation_flag() {
        // TDBXDATAMAP-carrying trailing stream.
        let (data, _, _, _) = write_dimension2_stream_payload(&Dim2StreamSpec::default());
        let decoded = decode_binary_payload(&data);
        assert!(decoded.trailing_stream_generation);
        assert!(!decoded.inline_generation);

        // Non-degenerate stream without the marker.
        let mut w = BitWriter::new();
        for _ in 0..40 {
            w.bit(false);
        }
        let start = w.bit;
        w.utf16_str("PIPE_SYSTEM_NAME");
        w.utf16_str("消防");
        let size = (w.bit - start) as u16;
        w.u16_le(size);
        w.bit(true);
        let decoded = decode_binary_payload(&w.bytes);
        assert!(decoded.stream.is_some());
        assert!(!decoded.trailing_stream_generation);

        // All-empty pseudo stream.
        let mut w = BitWriter::new();
        for _ in 0..40 {
            w.bit(false);
        }
        let start = w.bit;
        for _ in 0..3 {
            w.bit_short8(0);
        }
        let size = (w.bit - start) as u16;
        w.u16_le(size);
        w.bit(true);
        let pseudo = read_string_stream(&w.bytes).expect("pseudo stream is located");
        assert!(pseudo.entries.iter().all(|e| e.text.is_empty()));
        assert!(!decode_binary_payload(&w.bytes).trailing_stream_generation);

        // AC1018 inline byte-string payload.
        let mut w = BitWriter::new();
        w.inline_str(b"PIPE_SYSTEM_NAME");
        w.inline_str(&[0xce, 0xdb, 0xcb, 0xae]);
        w.inline_str(b"TDBXDATAMAP_BLOCK_BEGIN_");
        let decoded = decode_binary_payload(&w.bytes);
        assert!(decoded.inline_generation);
        assert!(!decoded.trailing_stream_generation);
    }

    #[test]
    fn test_trim_diagonal_outlier_bookends_keeps_valid_diagonal_pipes() {
        // Real rectilinear 2.55m sprinkler pipe bracketed by 2km/5km diagonal misread bookends.
        let noisy = vec![
            [5_348_633.78, -198.83],
            [3_416_491.20, 379_942.74],
            [3_416_491.20, 378_667.74],
            [3_416_491.20, 381_217.74],
            [8_596_019.56, -198.83],
        ];
        assert_eq!(
            trim_diagonal_outlier_bookends(noisy),
            vec![
                [3_416_491.20, 379_942.74],
                [3_416_491.20, 378_667.74],
                [3_416_491.20, 381_217.74],
            ]
        );
        // Legitimate 2-point diagonal pipe and proportional 45-degree bend must stay intact.
        let diag2 = vec![[0.0, 0.0], [1000.0, 1000.0]];
        assert_eq!(trim_diagonal_outlier_bookends(diag2.clone()), diag2);
        let bend3 = vec![[0.0, 0.0], [1000.0, 0.0], [2000.0, 1000.0]];
        assert_eq!(trim_diagonal_outlier_bookends(bend3.clone()), bend3);
        // Legitimate 1.41m 45° pipe + 10mm rectilinear stub must NOT be trimmed.
        let diag_with_stub = vec![[0.0, 0.0], [1000.0, 1000.0], [1010.0, 1000.0]];
        assert_eq!(trim_diagonal_outlier_bookends(diag_with_stub.clone()), diag_with_stub);
    }
}
