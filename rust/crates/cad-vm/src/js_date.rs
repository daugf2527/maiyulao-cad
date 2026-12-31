//! Pure-Rust deterministic Date implementation (UTC proleptic Gregorian arithmetic).
//! Zero external timezone or clock crate dependencies; deterministic across all hosts.
use super::heap::{Heap, HeapId, JsNumber, VmValue};
use super::js_value;
use anyhow::{Context, Result, bail, ensure};

const LIMIT: f64 = 8_640_000_000_000_000.0;
const DAY: i64 = 86_400_000;

fn number(value: f64) -> VmValue {
    VmValue::Number(JsNumber::new(value))
}

fn clip(ms: f64) -> f64 {
    if !ms.is_finite() || ms.abs() > LIMIT {
        f64::NAN
    } else {
        ms.trunc() + 0.0
    }
}

/// Proleptic Gregorian arithmetic (Howard Hinnant algorithm), including astronomical year zero.
fn days_from_civil(year: i64, month: i64, date: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let y = year - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let d = (153 * m + 2) / 5 + date - 1;
    era * 146_097 + y * 365 + y / 4 - y / 100 + d - 719_468
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Parts {
    year: i64,
    month: u32,
    date: u32,
    day: u32,
    hours: u32,
    minutes: u32,
    seconds: u32,
    millis: u32,
}

fn parts(ms: f64) -> Option<Parts> {
    if !ms.is_finite() || ms.abs() > LIMIT + 3.0 * DAY as f64 {
        return None;
    }
    let ms = ms as i64;
    let days = ms.div_euclid(DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let date = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let time = ms.rem_euclid(DAY);
    Some(Parts {
        year,
        month: month as u32,
        date: date as u32,
        day: (days + 4).rem_euclid(7) as u32,
        hours: (time / 3_600_000) as u32,
        minutes: (time / 60_000 % 60) as u32,
        seconds: (time / 1000 % 60) as u32,
        millis: (time % 1000) as u32,
    })
}

fn components(heap: &Heap, args: &[VmValue]) -> Result<f64> {
    let mut values = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (index, arg) in args.iter().take(7).enumerate() {
        values[index] = js_value::to_number(heap, arg)?.trunc();
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Ok(f64::NAN);
    }
    let [mut year, month, date, hours, minutes, seconds, millis] = values;
    if (0.0..=99.0).contains(&year) {
        year += 1900.0;
    }
    if year.abs() > 1_000_000.0 || month.abs() > 10_000_000.0 {
        return Ok(f64::NAN);
    }
    let month = month as i64;
    let year = year as i64 + month.div_euclid(12);
    let day = days_from_civil(year, month.rem_euclid(12) + 1, 1) as f64 + date - 1.0;
    let time = hours * 3_600_000.0 + minutes * 60_000.0 + seconds * 1000.0 + millis;
    Ok(clip(day * DAY as f64 + time))
}

pub(super) fn construct(heap: &mut Heap, args: &[VmValue]) -> Result<VmValue> {
    let ms = match args {
        [] => heap.now_ms() as f64,
        [value] => {
            if let VmValue::Reference(id) = value {
                if let Some(ms) = heap.date_value(*id) {
                    return heap.new_date(clip(ms));
                }
            }
            match js_value::to_primitive(heap, value)? {
                VmValue::String(text) => parse(&text),
                value => js_value::to_number(heap, &value)?,
            }
        }
        _ => components(heap, args)?,
    };
    heap.new_date(clip(ms))
}

pub(super) fn static_call(heap: &mut Heap, name: &str, args: &[VmValue]) -> Result<VmValue> {
    match name.strip_prefix("Date.").unwrap_or(name) {
        "Date" | "call" => Ok(VmValue::String(display(heap.now_ms() as f64))),
        "now" => Ok(number(heap.now_ms() as f64)),
        "parse" => Ok(number(parse(&js_value::to_string(
            heap,
            args.first().unwrap_or(&VmValue::Undefined),
        )?))),
        "UTC" => Ok(number(components(heap, args)?)),
        _ => bail!("TypeError: Date.{name} is not a function"),
    }
}

pub(super) fn method(heap: &Heap, id: HeapId, name: &str, _args: &[VmValue]) -> Result<VmValue> {
    let Some(ms) = heap.date_value(id) else {
        bail!("TypeError: Date.{name} called on incompatible receiver")
    };
    let ms = clip(ms);
    match name {
        "getTime" | "valueOf" => return Ok(number(ms)),
        "getTimezoneOffset" => {
            return Ok(number(if ms.is_finite() { 0.0 } else { f64::NAN }));
        }
        "toISOString" => return Ok(VmValue::String(iso(ms)?)),
        "toJSON" => {
            return Ok(if ms.is_finite() {
                VmValue::String(iso(ms)?)
            } else {
                VmValue::Null
            });
        }
        "toString" => return Ok(VmValue::String(display(ms))),
        _ => {}
    }
    let field = if let Some(field) = name.strip_prefix("getUTC") {
        field
    } else if let Some(field) = name.strip_prefix("get") {
        field
    } else {
        bail!("TypeError: Date.{name} is not a function");
    };
    ensure!(
        matches!(
            field,
            "FullYear"
                | "Month"
                | "Date"
                | "Day"
                | "Hours"
                | "Minutes"
                | "Seconds"
                | "Milliseconds"
        ),
        "TypeError: Date.{name} is not a function"
    );
    if !ms.is_finite() {
        return Ok(number(f64::NAN));
    }
    let Some(p) = parts(ms) else {
        return Ok(number(f64::NAN));
    };
    Ok(number(match field {
        "FullYear" => p.year as f64,
        "Month" => (p.month - 1) as f64,
        "Date" => p.date as f64,
        "Day" => p.day as f64,
        "Hours" => p.hours as f64,
        "Minutes" => p.minutes as f64,
        "Seconds" => p.seconds as f64,
        "Milliseconds" => p.millis as f64,
        _ => bail!("TypeError: Date.{name} is not a function"),
    }))
}

pub(super) fn locale(heap: &Heap, args: &[VmValue]) -> Result<VmValue> {
    let Some(VmValue::Reference(id)) = args.first() else {
        bail!("TypeError: Date locale method requires a Date receiver")
    };
    let ms = heap
        .date_value(*id)
        .context("TypeError: Date locale method requires a Date receiver")?;
    let ms = clip(ms);
    if !ms.is_finite() {
        return Ok(VmValue::String("Invalid Date".into()));
    }
    let Some(p) = parts(ms) else {
        return Ok(VmValue::String("Invalid Date".into()));
    };
    let method_name = js_value::to_string(heap, args.get(1).unwrap_or(&VmValue::Undefined))?;
    let text = match method_name.as_str() {
        "toLocaleDateString" => format!("{:04}-{:02}-{:02}", p.year, p.month, p.date),
        "toLocaleTimeString" => format!("{:02}:{:02}:{:02}", p.hours, p.minutes, p.seconds),
        _ => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            p.year, p.month, p.date, p.hours, p.minutes, p.seconds
        ),
    };
    Ok(VmValue::String(text))
}

pub(super) fn iso(ms: f64) -> Result<String> {
    let ms = clip(ms);
    let Some(p) = parts(ms) else {
        bail!("RangeError: Invalid time value");
    };
    let year = if (0..=9999).contains(&p.year) {
        format!("{:04}", p.year)
    } else {
        format!("{:+07}", p.year)
    };
    Ok(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        p.month, p.date, p.hours, p.minutes, p.seconds, p.millis
    ))
}

pub(super) fn display(ms: f64) -> String {
    let ms = clip(ms);
    if !ms.is_finite() {
        return "Invalid Date".into();
    }
    let Some(p) = parts(ms) else {
        return "Invalid Date".into();
    };
    let weekdays = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let weekday = weekdays.get(p.day as usize).copied().unwrap_or("Thu");
    let month = months
        .get(p.month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("Jan");
    let year = if p.year < 0 {
        format!("-{:04}", -p.year)
    } else {
        format!("{:04}", p.year)
    };
    format!(
        "{weekday} {month} {:02} {year} {:02}:{:02}:{:02} GMT+0000",
        p.date, p.hours, p.minutes, p.seconds
    )
}

fn digits(bytes: &[u8], position: &mut usize, count: usize) -> Option<i64> {
    let slice = bytes.get(*position..position.checked_add(count)?)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value = slice
        .iter()
        .fold(0i64, |value, digit| value * 10 + (digit - b'0') as i64);
    *position += count;
    Some(value)
}

fn parse_iso(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let year = match bytes.first() {
        Some(b'+' | b'-') => {
            let negative = bytes[0] == b'-';
            i += 1;
            let value = digits(bytes, &mut i, 6)?;
            if negative && value == 0 {
                return None;
            }
            if negative { -value } else { value }
        }
        _ => digits(bytes, &mut i, 4)?,
    };
    let mut month = 1;
    let mut date = 1;
    if bytes.get(i) == Some(&b'-') {
        i += 1;
        month = digits(bytes, &mut i, 2)?;
        if bytes.get(i) == Some(&b'-') {
            i += 1;
            date = digits(bytes, &mut i, 2)?;
        }
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&date) {
        return None;
    }
    let day = days_from_civil(year, month, date) as f64;
    if i == bytes.len() {
        return Some(clip(day * DAY as f64));
    }
    if !matches!(bytes.get(i), Some(b'T' | b't' | b' ')) {
        return None;
    }
    i += 1;
    let hours = digits(bytes, &mut i, 2)?;
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let minutes = digits(bytes, &mut i, 2)?;
    let mut seconds = 0;
    let mut millis = 0;
    let mut fraction_nonzero = false;
    if bytes.get(i) == Some(&b':') {
        i += 1;
        seconds = digits(bytes, &mut i, 2)?;
        if bytes.get(i) == Some(&b'.') {
            i += 1;
            let start = i;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                let digit = bytes[i] - b'0';
                fraction_nonzero |= digit != 0;
                if i - start < 3 {
                    millis = millis * 10 + digit as i64;
                }
                i += 1;
            }
            if i == start {
                return None;
            }
            for _ in (i - start)..3 {
                millis *= 10;
            }
        }
    }
    if hours > 24
        || minutes > 59
        || seconds > 59
        || (hours == 24 && (minutes != 0 || seconds != 0 || fraction_nonzero))
    {
        return None;
    }
    let wall =
        day * DAY as f64 + (hours * 3_600_000 + minutes * 60_000 + seconds * 1000 + millis) as f64;
    if i == bytes.len() {
        return Some(clip(wall));
    }
    let offset = match bytes[i] {
        b'Z' | b'z' => {
            i += 1;
            0
        }
        b'+' | b'-' => {
            let sign = if bytes[i] == b'+' { 1 } else { -1 };
            i += 1;
            let hours = digits(bytes, &mut i, 2)?;
            if bytes.get(i) == Some(&b':') {
                i += 1;
            }
            let minutes = digits(bytes, &mut i, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            sign * (hours * 60 + minutes) * 60_000
        }
        _ => return None,
    };
    (i == bytes.len()).then(|| clip(wall - offset as f64))
}

fn parse_display(text: &str) -> Option<f64> {
    let fields: Vec<_> = text.split_whitespace().collect();
    if fields.len() < 6 {
        return None;
    }
    if fields.len() > 6 && !(fields[6].starts_with('(') && text.ends_with(')')) {
        return None;
    }
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|month| fields[1].eq_ignore_ascii_case(month))? as i64
        + 1;
    let date = fields[2].parse::<i64>().ok()?;
    let year = fields[3].parse::<i64>().ok()?;
    if !(1..=31).contains(&date) || !(-1_000_000..=1_000_000).contains(&year) {
        return None;
    }
    let clock: Vec<_> = fields[4].split(':').collect();
    if clock.len() != 3 {
        return None;
    }
    let h = clock[0].parse::<i64>().ok()?;
    let m = clock[1].parse::<i64>().ok()?;
    let s = clock[2].parse::<i64>().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..60).contains(&s) {
        return None;
    }
    let zone = fields[5].strip_prefix("GMT")?.as_bytes();
    if zone.len() != 5 || !matches!(zone[0], b'+' | b'-') {
        return None;
    }
    let mut i = 1;
    let oh = digits(zone, &mut i, 2)?;
    let om = digits(zone, &mut i, 2)?;
    if oh > 23 || om > 59 {
        return None;
    }
    let offset = (oh * 60 + om) * 60_000 * if zone[0] == b'+' { 1 } else { -1 };
    Some(clip(
        days_from_civil(year, month, date) as f64 * DAY as f64
            + (h * 3_600_000 + m * 60_000 + s * 1000 - offset) as f64,
    ))
}

fn parse(text: &str) -> f64 {
    if let Some(ms) = parse_iso(text) {
        return ms;
    }
    if let Some(ms) = parse_display(text) {
        return ms;
    }
    f64::NAN
}
