//! Bounded counters for PDF page content filters. They follow `hayro-syntax` 0.10
//! `Stream::decoded_data()`, which `Page::page_stream()` uses, including the inputs it accepts
//! leniently and the inputs it gives up on. No decoded stream is cached here.
use super::{CadError, Stream, INFLATE_COUNT_WINDOW};
use flate2::{Decompress, FlushDecompress, Status};
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Object};
use hayro_interpret::hayro_syntax::Filter;

/// Largest group one wrapper step can emit: a RunLength run or literal (ISO 32000-2 §7.4.5).
const MAX_GROUP: usize = 128;
/// DEFLATE's largest back-reference distance (RFC 1951 §3.2.5). The page reader retries a stream
/// that refers to data before its start against a window of this many zeros.
const DEFLATE_WINDOW: usize = 32 * 1024;
/// A non-final stored block holding `DEFLATE_WINDOW` bytes: BFINAL=0 and BTYPE=00, then LEN and
/// NLEN in little-endian order (RFC 1951 §3.2.4).
const STORED_WINDOW_HEADER: [u8; 5] = [0x00, 0x00, 0x80, 0xFF, 0x7F];

/// Filter names quoted in an unmeasurable-chain error. Every chain the preflight measures has at
/// most three entries (a leading Crypt, one wrapper and one codec), so this shows any rejected
/// chain's distinguishing part while keeping an adversarial `/Filter` array out of the error text.
const QUOTED_FILTERS: usize = 8;

/// Why a stream has no exact measured length.
#[derive(Clone, Copy)]
enum Stop {
    /// The page reader cannot decode it either, so it drops the stream.
    Undecodable,
    /// Its filter chain has no bounded counter here, so its decoding cost cannot be bounded.
    Unmeasurable,
    /// An intermediate filter output the page reader materializes whole already holds more than
    /// the budget: at least this many bytes.
    Exceeds(usize),
}

/// The chain shape is outside what this module counts. This is a property of the file, not of
/// the working-set budget: raising `CADPEEK_WORKING_SET_MB` never admits it, so it is reported as
/// a safety limit naming the chain rather than as memory exhaustion.
fn unmeasurable(stream: &Stream<'_>) -> CadError {
    let dict = stream.dict();
    let mut names: Vec<String> = match dict
        .get::<Name<'_>>(b"F")
        .or_else(|| dict.get::<Name<'_>>(b"Filter"))
    {
        Some(name) => vec![quote_name(name)],
        None => dict
            .get::<Array<'_>>(b"F")
            .or_else(|| dict.get::<Array<'_>>(b"Filter"))
            .map(|array| {
                array
                    .iter::<Name<'_>>()
                    .take(QUOTED_FILTERS + 1)
                    .map(quote_name)
                    .collect()
            })
            .unwrap_or_default(),
    };
    if names.len() > QUOTED_FILTERS {
        names.truncate(QUOTED_FILTERS);
        names.push("...".to_owned());
    }
    CadError::resource_limit(format!(
        "PDF page content stream filter chain [{}] cannot be measured safely before decoding. \
         The bounded preflight measures no filter, one ASCII85Decode, ASCIIHexDecode, \
         RunLengthDecode, FlateDecode or LZWDecode filter, or one ASCII85Decode, ASCIIHexDecode or \
         RunLengthDecode wrapper followed by FlateDecode or LZWDecode; re-save the PDF with a \
         single FlateDecode filter per content stream",
        names.join(" ")
    ))
}

fn quote_name(name: Name<'_>) -> String {
    format!("/{}", String::from_utf8_lossy(name.as_ref()))
}

/// Decoded length of one content stream. `Ok(None)` means the page reader fails to decode it, so
/// `Page::page_stream()` skips it as an array element and opens the page empty when it is the only
/// stream. A length above `cap` is returned as soon as it is known, because the page reader would
/// have materialized at least that much before reaching any later failure.
/// That includes an intermediate wrapper output above `cap`. A chain with no bounded counter
/// fails with a safety `ResourceLimit` naming the chain.
pub(super) fn stream_decoded_len(
    stream: &Stream<'_>,
    cap: usize,
) -> Result<Option<usize>, CadError> {
    match measure_stream(stream, cap) {
        Ok(len) | Err(Stop::Exceeds(len)) => Ok(Some(len)),
        Err(Stop::Undecodable) => Ok(None),
        Err(Stop::Unmeasurable) => Err(unmeasurable(stream)),
    }
}

fn measure_stream(stream: &Stream<'_>, cap: usize) -> Result<usize, Stop> {
    use Filter::{Ascii85Decode, AsciiHexDecode, FlateDecode, LzwDecode, RunLengthDecode};
    let chain = filter_chain(stream)?;
    let image = |f: &Filter| {
        matches!(
            f,
            Filter::DctDecode | Filter::JpxDecode | Filter::Jbig2Decode | Filter::CcittFaxDecode
        )
    };
    let external = matches!(
        stream.dict().get::<Object<'_>>(b"F"),
        Some(Object::String(_) | Object::Dict(_))
    );
    if external || chain.iter().any(|(f, _)| image(f)) {
        return Err(Stop::Undecodable);
    }
    // `raw_data()` has already applied a leading Crypt filter. Any later one fails to decode
    // after the filters before it have produced their output.
    let chain = match chain.split_first() {
        Some(((Filter::Crypt, _), rest)) => rest,
        _ => &chain[..],
    };
    let applied = chain.iter().position(|(f, _)| *f == Filter::Crypt);
    let raw = stream.raw_data();
    let (len, fails) = match &chain[..applied.unwrap_or(chain.len())] {
        [] => (raw.len(), false),
        [(w @ (Ascii85Decode | AsciiHexDecode | RunLengthDecode), _)] => {
            (wrapped_len(&raw, *w, cap)?, false)
        }
        [(c @ (FlateDecode | LzwDecode), params)] => codec_len(&raw, None, *c, params, cap)?,
        [(w @ (Ascii85Decode | AsciiHexDecode | RunLengthDecode), _), (c @ (FlateDecode | LzwDecode), params)] => {
            codec_len(&raw, Some(*w), *c, params, cap)?
        }
        _ => return Err(Stop::Unmeasurable),
    };
    if len <= cap && (fails || applied.is_some()) {
        return Err(Stop::Undecodable);
    }
    Ok(len)
}

/// The stream's filters, each paired with its decode parameters the way the page reader pairs
/// them: every name in a `/Filter` array takes the next `/DecodeParms` slot, recognized or not.
fn filter_chain<'a>(stream: &Stream<'a>) -> Result<Vec<(Filter, Dict<'a>)>, Stop> {
    let dict = stream.dict();
    let mut chain = Vec::new();
    if let Some(filter) = dict
        .get::<Name<'_>>(b"F")
        .or_else(|| dict.get::<Name<'_>>(b"Filter"))
        .and_then(|name| filter_from_name(&name))
    {
        let params = dict
            .get::<Dict<'a>>(b"DP")
            .or_else(|| dict.get::<Dict<'a>>(b"DecodeParms"))
            .unwrap_or_default();
        chain.push((filter, params));
    } else if let Some(names) = dict
        .get::<Array<'a>>(b"F")
        .or_else(|| dict.get::<Array<'a>>(b"Filter"))
    {
        let mut params = dict
            .get::<Array<'a>>(b"DP")
            .or_else(|| dict.get::<Array<'a>>(b"DecodeParms"))
            .map(|array| array.iter::<Object<'a>>());
        for name in names.iter::<Name<'_>>() {
            let slot = params
                .as_mut()
                .and_then(Iterator::next)
                .and_then(Object::into_dict)
                .unwrap_or_default();
            if let Some(filter) = filter_from_name(&name) {
                chain.push((filter, slot));
            }
        }
    }
    // Refuse to guess if this table and the page reader's ever disagree.
    if !chain.iter().map(|(f, _)| *f).eq(stream.filters()) {
        return Err(Stop::Unmeasurable);
    }
    Ok(chain)
}

/// Standard filter names and abbreviations (ISO 32000-2 Tables 6 and 92).
fn filter_from_name(name: &[u8]) -> Option<Filter> {
    Some(match name {
        b"ASCIIHexDecode" | b"AHx" => Filter::AsciiHexDecode,
        b"ASCII85Decode" | b"A85" => Filter::Ascii85Decode,
        b"LZWDecode" | b"LZW" => Filter::LzwDecode,
        b"FlateDecode" | b"Fl" => Filter::FlateDecode,
        b"RunLengthDecode" | b"RL" => Filter::RunLengthDecode,
        b"CCITTFaxDecode" | b"CCF" => Filter::CcittFaxDecode,
        b"JBIG2Decode" => Filter::Jbig2Decode,
        b"DCTDecode" | b"DCT" => Filter::DctDecode,
        b"JPXDecode" => Filter::JpxDecode,
        b"Crypt" => Filter::Crypt,
        _ => return None,
    })
}

fn wrapped_len(raw: &[u8], wrapper: Filter, cap: usize) -> Result<usize, Stop> {
    let mut input = Payload::new(raw, Some(wrapper), usize::MAX);
    let mut window = vec![0u8; INFLATE_COUNT_WINDOW];
    while !input.done && input.emitted <= cap {
        input.read(&mut window)?;
    }
    Ok(input.emitted)
}

/// Decoded length of a Flate or LZW stream, optionally behind one wrapper, and whether the
/// predictor step will then reject the output. With a predictor the length is the codec output,
/// which bounds the predicted length from above and is what the page reader allocates.
fn codec_len(
    raw: &[u8],
    wrapper: Option<Filter>,
    codec: Filter,
    params: &Dict<'_>,
    cap: usize,
) -> Result<(usize, bool), Stop> {
    // The predictor step runs on the codec's output buffer and never grows it: TIFF (2) rewrites
    // each row in place and PNG (10-15) drops one tag byte per row, then truncates. The codec
    // output is therefore the peak allocation and an upper bound on the predicted length.
    let fails = predictor_rejects(params);
    // The page reader materializes the whole wrapper output before decoding it.
    let max_prefix = if wrapper.is_some() {
        cap.max(INFLATE_COUNT_WINDOW)
    } else {
        usize::MAX
    };
    let mut window = vec![0u8; INFLATE_COUNT_WINDOW];
    let mut input = Payload::new(raw, wrapper, max_prefix);
    let count = if codec == Filter::FlateDecode {
        let first = inflate_pass(&mut input, &mut window, cap, false);
        input.drain(&mut window)?;
        match first? {
            Pass {
                count,
                failed: true,
            } if count <= cap => {
                let mut input = Payload::new(raw, wrapper, max_prefix);
                inflate_pass(&mut input, &mut window, cap, true)?.count
            }
            pass => pass.count,
        }
    } else {
        let early = params.get::<u8>(b"EarlyChange").is_none_or(|e| e != 0);
        let count = lzw_len(&mut input, &mut window, cap, early);
        // A wrapper failure or oversized wrapper output takes effect before LZW runs.
        input.drain(&mut window)?;
        count?
    };
    Ok((count, fails))
}

/// Parameters the page reader's predictor step gives up on after decoding. `/Predictor 1`, the
/// default, leaves the output untouched.
fn predictor_rejects(params: &Dict<'_>) -> bool {
    let predictor = params.get::<u32>(b"Predictor").unwrap_or(1);
    if predictor == 1 {
        return false;
    }
    let colors = params.get::<usize>(b"Colors").unwrap_or(1);
    let bits = params.get::<usize>(b"BitsPerComponent").unwrap_or(8);
    let columns = params.get::<usize>(b"Columns").unwrap_or(1);
    let row_len = colors
        .checked_mul(bits)
        .and_then(|pixel| columns.checked_mul(pixel))
        .map(|row| row.div_ceil(8));
    !matches!(bits, 1 | 2 | 4 | 8 | 16)
        || !matches!(row_len, Some(1..))
        || !matches!(predictor, 2 | 10..=15)
}

/// Decodes whole wrapper groups into a reusable input window.
struct Payload<'a> {
    raw: &'a [u8],
    wrapper: Option<Filter>,
    emitted: usize,
    max_prefix: usize,
    done: bool,
    fault: Option<Stop>,
}

impl<'a> Payload<'a> {
    fn new(raw: &'a [u8], wrapper: Option<Filter>, max_prefix: usize) -> Self {
        Self {
            raw,
            wrapper,
            emitted: 0,
            max_prefix,
            done: false,
            fault: None,
        }
    }

    fn read(&mut self, out: &mut [u8]) -> Result<usize, Stop> {
        if let Some(stop) = self.fault {
            return Err(stop);
        }
        let mut n = 0;
        while !self.done && out.len() - n >= MAX_GROUP {
            let step = match self.wrapper {
                Some(Filter::Ascii85Decode) => self.ascii85(&mut out[n..]),
                Some(Filter::AsciiHexDecode) => self.hex(&mut out[n..]),
                Some(Filter::RunLengthDecode) => self.run(&mut out[n..]),
                None => Ok(self.copy(&mut out[n..])),
                _ => Err(Stop::Unmeasurable),
            };
            match step {
                Ok(size) => n += size,
                Err(stop) => {
                    self.fault = Some(stop);
                    return Err(stop);
                }
            }
        }
        self.emitted = self.emitted.saturating_add(n);
        // The page reader holds the whole wrapper output before the codec runs, so once it passes
        // the budget that many bytes are already charged, whatever the codec would do next.
        if self.emitted > self.max_prefix {
            let stop = Stop::Exceeds(self.emitted);
            self.fault = Some(stop);
            return Err(stop);
        }
        Ok(n)
    }

    /// Decode the rest so that a wrapper failure anywhere is seen, as the page reader sees it.
    fn drain(&mut self, buf: &mut [u8]) -> Result<(), Stop> {
        while !self.done {
            self.read(buf)?;
        }
        Ok(())
    }

    fn copy(&mut self, out: &mut [u8]) -> usize {
        let size = self.raw.len().min(out.len());
        out[..size].copy_from_slice(&self.raw[..size]);
        self.raw = &self.raw[size..];
        self.done = self.raw.is_empty();
        size
    }

    fn next_char(&mut self, end: u8) -> Option<u8> {
        while let Some((&ch, rest)) = self.raw.split_first() {
            self.raw = rest;
            if ch == end {
                self.raw = &[];
                return None;
            }
            if !matches!(ch, 0 | 9 | 10 | 12 | 13 | 32) {
                return Some(ch);
            }
        }
        None
    }

    /// An odd final digit is followed by an implied 0.
    fn hex(&mut self, out: &mut [u8]) -> Result<usize, Stop> {
        let digit = |b: u8| {
            char::from(b)
                .to_digit(16)
                .map(|d| d as u8)
                .ok_or(Stop::Undecodable)
        };
        let Some(hi) = self.next_char(b'>') else {
            self.done = true;
            return Ok(0);
        };
        let lo = self.next_char(b'>').unwrap_or(b'0');
        out[0] = (digit(hi)? << 4) | digit(lo)?;
        Ok(1)
    }

    /// A missing `~>` and a final partial group are accepted (PDFBOX-5910). `z` inside a group
    /// first flushes the partial group.
    fn ascii85(&mut self, out: &mut [u8]) -> Result<usize, Stop> {
        let mut value = 0u64;
        let mut digits = 0usize;
        while digits < 5 {
            let before = self.raw;
            match self.next_char(b'~') {
                Some(b'z') if digits == 0 => {
                    out[..4].fill(0);
                    return Ok(4);
                }
                Some(b'z') => {
                    self.raw = before;
                    break;
                }
                Some(ch @ b'!'..=b'u') => {
                    value = value * 85 + u64::from(ch - b'!');
                    digits += 1;
                }
                Some(_) => return Err(Stop::Undecodable),
                None => break,
            }
        }
        match digits {
            0 => {
                self.done = true;
                Ok(0)
            }
            1 => Err(Stop::Undecodable),
            _ => {
                for _ in digits..5 {
                    value = value * 85 + 84;
                }
                let value = u32::try_from(value).map_err(|_| Stop::Undecodable)?;
                out[..4].copy_from_slice(&value.to_be_bytes());
                Ok(digits - 1)
            }
        }
    }

    /// A truncated literal ends the data (PDFBOX-3990); a missing length byte or repeat byte
    /// fails the stream.
    fn run(&mut self, out: &mut [u8]) -> Result<usize, Stop> {
        let (&tag, rest) = self.raw.split_first().ok_or(Stop::Undecodable)?;
        if tag == 128 {
            self.done = true;
            return Ok(0);
        }
        if tag < 128 {
            let n = usize::from(tag) + 1;
            let Some(literal) = rest.get(..n) else {
                self.done = true;
                return Ok(0);
            };
            out[..n].copy_from_slice(literal);
            self.raw = &rest[n..];
            return Ok(n);
        }
        let (&byte, tail) = rest.split_first().ok_or(Stop::Undecodable)?;
        self.raw = tail;
        let n = 257 - usize::from(tag);
        out[..n].fill(byte);
        Ok(n)
    }
}

struct Pass {
    count: usize,
    failed: bool,
}

/// One inflate attempt over the optional zlib header's body. Input that runs out, or stops
/// making progress, keeps what was produced, as does a corrupt stream (`failed`).
fn inflate_pass(
    input: &mut Payload<'_>,
    buf: &mut [u8],
    cap: usize,
    zero_window: bool,
) -> Result<Pass, Stop> {
    let mut inflater = Decompress::new(false);
    let mut out = vec![0u8; INFLATE_COUNT_WINDOW];
    let base = if zero_window {
        preset_zero_window(&mut inflater, &mut out)?
    } else {
        0
    };
    let mut size = input.read(buf)?;
    let mut offset = match &buf[..size] {
        [a, b, ..]
            if a & 15 == 8 && b & 32 == 0 && u16::from_be_bytes([*a, *b]).is_multiple_of(31) =>
        {
            2
        }
        _ => 0,
    };
    loop {
        let before = (inflater.total_in(), inflater.total_out());
        let step = inflater.decompress(&buf[offset..size], &mut out, FlushDecompress::None);
        let count = usize::try_from(inflater.total_out() - base).map_err(|_| Stop::Unmeasurable)?;
        if count > cap {
            return Ok(Pass {
                count,
                failed: false,
            });
        }
        match step {
            Err(_) => {
                return Ok(Pass {
                    count,
                    failed: true,
                })
            }
            Ok(Status::StreamEnd) => {
                return Ok(Pass {
                    count,
                    failed: false,
                })
            }
            Ok(_) => {}
        }
        offset +=
            usize::try_from(inflater.total_in() - before.0).map_err(|_| Stop::Unmeasurable)?;
        let progressed = before != (inflater.total_in(), inflater.total_out());
        if offset == size {
            (size, offset) = (input.read(buf)?, 0);
            if size > 0 {
                continue;
            }
        }
        if !progressed {
            return Ok(Pass {
                count,
                failed: false,
            });
        }
    }
}

/// Make the first `DEFLATE_WINDOW` bytes of history zeros by inflating a stored block of zeros.
/// Returns the output to discount.
fn preset_zero_window(inflater: &mut Decompress, out: &mut [u8]) -> Result<u64, Stop> {
    let mut block = STORED_WINDOW_HEADER.to_vec();
    block.resize(STORED_WINDOW_HEADER.len() + DEFLATE_WINDOW, 0);
    let target = DEFLATE_WINDOW as u64;
    while inflater.total_out() < target {
        let before = (inflater.total_in(), inflater.total_out());
        let used = usize::try_from(before.0).map_err(|_| Stop::Unmeasurable)?;
        inflater
            .decompress(&block[used..], out, FlushDecompress::None)
            .map_err(|_| Stop::Unmeasurable)?;
        if before == (inflater.total_in(), inflater.total_out()) {
            return Err(Stop::Unmeasurable);
        }
    }
    Ok(inflater.total_out())
}

/// PDF LZW is MSB first. Only the length of each dictionary entry is
/// needed, including the special next-code case (previous string + 1).
fn lzw_len(
    input: &mut Payload<'_>,
    buf: &mut [u8],
    cap: usize,
    early: bool,
) -> Result<usize, Stop> {
    let mut lengths = [1usize; 4096];
    let (mut next, mut previous) = (258usize, 0usize);
    let (mut bits, mut available) = (0u32, 0u32);
    let mut total = 0usize;
    loop {
        let n = input.read(buf)?;
        if n == 0 {
            return Ok(total);
        }
        for &byte in &buf[..n] {
            bits = (bits << 8) | u32::from(byte);
            available += 8;
            let width = match next + usize::from(early) {
                0..=511 => 9,
                512..=1023 => 10,
                1024..=2047 => 11,
                _ => 12,
            };
            if available < width {
                continue;
            }
            available -= width;
            let code = ((bits >> available) & ((1 << width) - 1)) as usize;
            match code {
                256 => {
                    next = 258;
                    previous = 0;
                    continue;
                }
                257 => return Ok(total),
                _ if code > next || (code == next && previous == 0) => {
                    return Err(Stop::Undecodable)
                }
                _ => {}
            }
            if previous > 0 && next < lengths.len() {
                lengths[next] = previous + 1;
                next += 1;
            }
            previous = lengths[code];
            total = total.saturating_add(previous);
            if total > cap {
                return Ok(total);
            }
        }
    }
}
