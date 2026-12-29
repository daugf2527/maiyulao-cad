//! Bounded counters for PDF page content filters. No decoded stream is cached here.
use super::{CadError, Stream, INFLATE_COUNT_WINDOW};
use flate2::{Decompress, FlushDecompress, Status};
use hayro_interpret::hayro_syntax::object::{Array, Dict, Object};
use hayro_interpret::hayro_syntax::Filter;

fn unmeasurable() -> CadError {
    CadError::resource_memory_limit(
        "PDF page content stream cannot be measured safely within the working-set budget",
    )
}

pub(super) fn stream_decoded_len(stream: &Stream<'_>, cap: usize) -> Result<usize, CadError> {
    use Filter::{Ascii85Decode, AsciiHexDecode, FlateDecode, LzwDecode, RunLengthDecode};
    let filters = stream.filters();
    let (wrapper, codec) = match filters.as_slice() {
        [] => return Ok(stream.raw_data().len()),
        [f @ (FlateDecode | LzwDecode)] => (None, Some(*f)),
        [w @ (Ascii85Decode | AsciiHexDecode | RunLengthDecode)] => (Some(*w), None),
        [w @ (Ascii85Decode | AsciiHexDecode | RunLengthDecode), f @ (FlateDecode | LzwDecode)] => {
            (Some(*w), Some(*f))
        }
        _ => return Err(unmeasurable()),
    };
    let raw = stream.raw_data();
    let mut input = Payload {
        raw: &raw,
        wrapper,
        emitted: 0,
        max_prefix: if codec.is_some() && wrapper.is_some() {
            cap.max(INFLATE_COUNT_WINDOW)
        } else {
            usize::MAX
        },
    };
    let mut window = vec![0u8; INFLATE_COUNT_WINDOW];
    let Some(codec) = codec else {
        while input.emitted <= cap && input.read(&mut window)? > 0 {}
        return Ok(input.emitted);
    };

    // A prefix is also materialized by the page reader. Check its entire
    // length, including any bytes after an early inner end marker.
    let early = early_change(stream, filters.len())?;
    let count = if codec == FlateDecode {
        inflated_len(&mut input, &mut window, cap)?
    } else {
        lzw_len(&mut input, &mut window, cap, early)?
    };
    if wrapper.is_some() && count <= cap {
        while input.read(&mut window)? > 0 {}
    }
    Ok(count)
}

// Match the stream reader's dictionary/array distinction, including null
// placeholders. Predictor transforms have separate row buffers and are not
// safe to admit solely from their compressed length.
fn early_change(stream: &Stream<'_>, count: usize) -> Result<bool, CadError> {
    let dict = stream.dict();
    let array_filters = dict
        .get::<Array<'_>>(b"F")
        .or_else(|| dict.get::<Array<'_>>(b"Filter"));
    let params = if array_filters.is_some() {
        dict.get::<Array<'_>>(b"DP")
            .or_else(|| dict.get::<Array<'_>>(b"DecodeParms"))
            .and_then(|array| array.iter::<Object<'_>>().nth(count - 1))
            .and_then(Object::into_dict)
    } else {
        dict.get::<Dict<'_>>(b"DP")
            .or_else(|| dict.get::<Dict<'_>>(b"DecodeParms"))
    };
    let Some(params) = params else {
        return Ok(true);
    };
    if params.get::<u32>(b"Predictor").unwrap_or(1) != 1 {
        return Err(unmeasurable());
    }
    Ok(params.get::<u8>(b"EarlyChange").unwrap_or(1) != 0)
}

/// Decode whole groups into a reusable input window. The largest possible
/// RunLength group is 128 bytes. All other groups fit in four bytes.
struct Payload<'a> {
    raw: &'a [u8],
    wrapper: Option<Filter>,
    emitted: usize,
    max_prefix: usize,
}

impl Payload<'_> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize, CadError> {
        let mut n = 0;
        while !self.raw.is_empty() && out.len() - n >= 128 {
            n += match self.wrapper {
                Some(Filter::Ascii85Decode) => self.ascii85(&mut out[n..])?,
                Some(Filter::AsciiHexDecode) => self.hex(&mut out[n..])?,
                Some(Filter::RunLengthDecode) => self.run(&mut out[n..])?,
                None => {
                    let size = self.raw.len().min(out.len());
                    out[..size].copy_from_slice(&self.raw[..size]);
                    self.raw = &self.raw[size..];
                    n = size;
                    break;
                }
                _ => return Err(unmeasurable()),
            };
        }
        self.emitted = self.emitted.saturating_add(n);
        if self.emitted > self.max_prefix {
            return Err(unmeasurable());
        }
        Ok(n)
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

    fn hex(&mut self, out: &mut [u8]) -> Result<usize, CadError> {
        let digit = |b: u8| char::from(b).to_digit(16).ok_or_else(unmeasurable);
        let Some(hi) = self.next_char(b'>') else {
            return Ok(0);
        };
        let lo = self.next_char(b'>').unwrap_or(b'0');
        out[0] = ((digit(hi)? << 4) | digit(lo)?) as u8;
        Ok(1)
    }

    fn ascii85(&mut self, out: &mut [u8]) -> Result<usize, CadError> {
        let mut value = 0u64;
        let mut digits = 0usize;
        for _ in 0..5 {
            let digit = match self.next_char(b'~') {
                Some(b'z') if digits == 0 => {
                    out[..4].fill(0);
                    return Ok(4);
                }
                Some(ch @ b'!'..=b'u') => {
                    digits += 1;
                    ch - b'!'
                }
                Some(_) => return Err(unmeasurable()),
                None if digits == 0 => return Ok(0),
                None => 84,
            };
            value = value * 85 + u64::from(digit);
        }
        if digits < 2 || value > u64::from(u32::MAX) {
            return Err(unmeasurable());
        }
        out[..4].copy_from_slice(&(value as u32).to_be_bytes());
        Ok(digits - 1)
    }

    fn run(&mut self, out: &mut [u8]) -> Result<usize, CadError> {
        let (&tag, rest) = self.raw.split_first().ok_or_else(unmeasurable)?;
        if tag == 128 {
            self.raw = &[];
            return Ok(0);
        }
        if tag < 128 {
            let n = usize::from(tag) + 1;
            out[..n].copy_from_slice(rest.get(..n).ok_or_else(unmeasurable)?);
            self.raw = &rest[n..];
            return Ok(n);
        }
        let (&byte, tail) = rest.split_first().ok_or_else(unmeasurable)?;
        self.raw = tail;
        let n = 257 - usize::from(tag);
        out[..n].fill(byte);
        Ok(n)
    }
}

// Strip the same optional zlib header as the PDF reader. Reject incomplete
// DEFLATE data instead of retrying it with an unbounded decoder.
fn inflated_len(input: &mut Payload<'_>, buf: &mut [u8], cap: usize) -> Result<usize, CadError> {
    let mut inflater = Decompress::new(false);
    let mut out = vec![0u8; INFLATE_COUNT_WINDOW];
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
        let before = inflater.total_in();
        let previous = inflater.total_out();
        let step = inflater
            .decompress(&buf[offset..size], &mut out, FlushDecompress::None)
            .map_err(|_| unmeasurable())?;
        let count = usize::try_from(inflater.total_out()).map_err(|_| unmeasurable())?;
        if count > cap || step == Status::StreamEnd {
            return Ok(count);
        }
        let consumed = (inflater.total_in() - before) as usize;
        offset += consumed;
        if offset == size && size != 0 {
            size = input.read(buf)?;
            offset = 0;
        } else if consumed == 0 && previous == inflater.total_out() {
            return Err(unmeasurable());
        }
    }
}

/// PDF LZW is MSB first. Only the length of each dictionary entry is
/// needed, including the special next-code case (previous string + 1).
fn lzw_len(
    input: &mut Payload<'_>,
    buf: &mut [u8],
    cap: usize,
    early: bool,
) -> Result<usize, CadError> {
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
                _ if code > next || (code == next && previous == 0) => return Err(unmeasurable()),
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
