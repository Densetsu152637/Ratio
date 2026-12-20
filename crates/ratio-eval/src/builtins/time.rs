//! `time` (chapter 06, `data`): the pure half. `Instant` is a record `{ micros }`, a UTC
//! timestamp in microseconds since the Unix epoch; `Date` is `{ year, month, day, hour, minute,
//! second, weekday }` with `weekday` the ISO day (Monday 1 to Sunday 7). Reading the clock
//! (`now`, `since`, `today`) and `sleep` are effects the interpreter answers with the host's
//! clock (`crate::control`); these functions compute on what they are given.
//!
//! **Time zones.** Without a zone database a pure function knows only `UTC` (and `Z`) and fixed
//! offsets (`+02:00`, `-0530`); an IANA name such as `Europe/Paris` is refused (`Invalid`), as
//! is `local`, which only `time.today` (an effect, answered with the host's local offset) reads.
//!
//! **Formats** are `strftime`-style, on this set: `%Y` `%m` `%d` `%e` `%H` `%M` `%S` `%f`
//! (microseconds, six digits), `%j`, `%y`, `%a` `%A` `%b` `%B`, `%z` (`+0200`), `%Z` (`UTC` or
//! `+02:00`), `%F` (`%Y-%m-%d`), `%T` (`%H:%M:%S`), `%s` (seconds since the epoch) and `%%`.
//! Any other `%` sequence is `Invalid`. `parse` reads `%Y %m %d %H %M %S %f %z %%` (and `Z` for
//! `%z`) and the literal text between them; a text that does not match is `none`.
//!
//! Every result carries the labels of its arguments. `format` and `parse` are `linear` in the
//! format's and the text's length; their output is at most 32 characters per format character.

use super::data3::{layout, raise_invalid, record};
use super::{Args, arg, opt};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prepare::Prepared;
use crate::value::{Fault, Repr, Value};

const MICROS: i64 = 1_000_000;
const DAY: i64 = 86_400 * MICROS;

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Days since 1970-01-01 of a civil date (proleptic Gregorian; H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day count.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// A time zone's offset from UTC in minutes: `UTC`, `Z` or a fixed offset; `None` otherwise.
pub(crate) fn zone_offset(tz: &str) -> Option<i32> {
    let t = tz.trim();
    if matches!(t, "UTC" | "Z" | "utc" | "GMT") {
        return Some(0);
    }
    let t = t.strip_prefix("UTC").unwrap_or(t);
    let (sign, rest) = match t.as_bytes().first()? {
        b'+' => (1, &t[1..]),
        b'-' => (-1, &t[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) || rest.len() > 5 {
        return None;
    }
    let h: i32 = digits[..2].parse().ok()?;
    let m: i32 = digits[2..].parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(sign * (h * 60 + m))
}

/// The broken-down time of `micros` at `offset` minutes from UTC.
struct Parts {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    micro: i64,
    /// ISO weekday, Monday 1.
    weekday: i64,
    yday: i64,
}

fn parts(micros: i64, offset: i32) -> Option<Parts> {
    let local = micros.checked_add(i64::from(offset).checked_mul(60 * MICROS)?)?;
    let days = local.div_euclid(DAY);
    let rem = local.rem_euclid(DAY);
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was a Thursday (ISO 4).
    let weekday = (days + 3).rem_euclid(7) + 1;
    let yday = days - days_from_civil(year, 1, 1) + 1;
    Some(Parts {
        year,
        month,
        day,
        hour: rem / (3600 * MICROS),
        minute: rem / (60 * MICROS) % 60,
        second: rem / MICROS % 60,
        micro: rem % MICROS,
        weekday,
        yday,
    })
}

/// `Date` of `micros` at `offset` (for `time.date` and `time.today`).
pub(crate) fn date_value(
    p: &Prepared,
    heap: &Heap,
    micros: i64,
    offset: i32,
) -> Result<Value, Fault> {
    let _ = p;
    let t = parts(micros, offset).ok_or(Fault::Invalid("the date is out of range".to_owned()))?;
    crate::machine::record(
        heap,
        vec![
            ("year", Value::int(t.year)),
            ("month", Value::int(t.month)),
            ("day", Value::int(t.day)),
            ("hour", Value::int(t.hour)),
            ("minute", Value::int(t.minute)),
            ("second", Value::int(t.second)),
            ("weekday", Value::int(t.weekday)),
        ],
    )
}

/// An `Instant` argument's microseconds.
fn instant(cx: &Cx<'_>, v: &Value) -> Result<i64, RtError> {
    v.field("micros")
        .and_then(|m| m.as_int())
        .ok_or_else(|| raise_invalid(cx, "expected an Instant", v.labels))
}

fn duration(cx: &Cx<'_>, v: &Value) -> Result<i64, RtError> {
    match v.repr {
        Repr::Duration(us) => Ok(us),
        _ => Err(raise_invalid(cx, "expected a Duration", v.labels)),
    }
}

fn instant_value(cx: &Cx<'_>, micros: i64, labels: Labels) -> Result<Value, RtError> {
    record(cx, &layout(&["micros"]), vec![Value::int(micros)], labels)
}

fn zone(cx: &Cx<'_>, v: Option<&Value>) -> Result<(i32, Labels), RtError> {
    let Some(v) = v else {
        return Ok((0, Labels::NONE));
    };
    let t = v
        .as_text()
        .ok_or_else(|| raise_invalid(cx, "a time zone is text", v.labels))?;
    match zone_offset(t) {
        Some(o) => Ok((o, v.labels)),
        None => Err(raise_invalid(
            cx,
            "a time zone other than `UTC` or a fixed offset (`+02:00`): pure `time` built-ins \
             carry no zone database",
            v.labels,
        )),
    }
}

pub(super) fn add(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (t, d) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = t.quick() | d.labels;
    let sum = instant(cx, t)?
        .checked_add(duration(cx, d)?)
        .ok_or_else(|| raise_invalid(cx, "the instant overflows", labels))?;
    instant_value(cx, sum, labels)
}

pub(super) fn diff(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = a.quick() | b.quick();
    let d = instant(cx, a)?
        .checked_sub(instant(cx, b)?)
        .ok_or_else(|| raise_invalid(cx, "the duration overflows", labels))?;
    Ok(Value::duration(d).with_labels(labels))
}

pub(super) fn date(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let t = arg(cx, args, 0)?;
    let (off, zl) = zone(cx, opt(args, 1))?;
    let labels = t.quick() | zl;
    date_value(cx.p, cx.heap, instant(cx, t)?, off)
        .map(|v| v.with_labels(labels))
        .map_err(|f| cx.fault(f, labels))
}

pub(super) fn duration_of(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    let f = s
        .as_float()
        .ok_or_else(|| raise_invalid(cx, "expected a Float", s.labels))?;
    let us = f * 1e6;
    #[allow(clippy::cast_precision_loss, reason = "the bound of an i64")]
    if !us.is_finite() || us < 0.0 || us >= i64::MAX as f64 {
        return Err(raise_invalid(
            cx,
            "a duration is at least 0 and at most about 292,000 years",
            s.labels,
        ));
    }
    #[allow(clippy::cast_possible_truncation, reason = "checked above")]
    Ok(Value::duration(us.round() as i64).with_labels(s.labels))
}

pub(super) fn seconds(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let d = arg(cx, args, 0)?;
    #[allow(clippy::cast_precision_loss, reason = "a Float of seconds")]
    let s = duration(cx, d)? as f64 / 1e6;
    Ok(Value::float(s).with_labels(d.labels))
}

/// `1h 4m 3s`: hours, minutes and seconds, the zero parts left out; seconds keep up to three
/// decimals; below a second, `250ms` or `40µs`; nothing at all is `0s`.
fn show_duration(us: i64) -> String {
    let mut out = String::new();
    if us < 0 {
        out.push('-');
    }
    let u = us.unsigned_abs();
    if u == 0 {
        return "0s".to_owned();
    }
    if u < 1_000 {
        return format!("{out}{u}µs");
    }
    if u < 1_000_000 {
        let ms = u / 1_000;
        let rest = u % 1_000;
        return if rest == 0 {
            format!("{out}{ms}ms")
        } else {
            format!("{out}{ms}.{rest:03}ms")
                .trim_end_matches('0')
                .to_owned()
        };
    }
    let h = u / 3_600_000_000;
    let m = u / 60_000_000 % 60;
    let s = u / 1_000_000 % 60;
    let ms = u / 1_000 % 1_000;
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 || ms > 0 {
        if ms > 0 {
            let frac = format!("{ms:03}");
            parts.push(format!("{s}.{}s", frac.trim_end_matches('0')));
        } else {
            parts.push(format!("{s}s"));
        }
    }
    out.push_str(&parts.join(" "));
    out
}

pub(super) fn show(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let d = arg(cx, args, 0)?;
    let s = show_duration(duration(cx, d)?);
    Value::new_text(cx.heap, s)
        .map(|v| v.with_labels(d.labels))
        .map_err(|f| cx.fault(f, d.labels))
}

pub(super) fn s_format(a: &Args) -> super::Sizes {
    super::Sizes::n(super::sz(a, 1).saturating_add(8))
}

pub(super) fn s_parse(a: &Args) -> super::Sizes {
    super::Sizes::n(super::sz(a, 0).saturating_add(super::sz(a, 1)))
}

const DEFAULT_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";
const DEFAULT_PARSE: &str = "%Y-%m-%dT%H:%M:%S%z";

fn offset_text(off: i32, colon: bool) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.unsigned_abs();
    if colon {
        format!("{sign}{:02}:{:02}", a / 60, a % 60)
    } else {
        format!("{sign}{:02}{:02}", a / 60, a % 60)
    }
}

pub(super) fn format(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let t = arg(cx, args, 0)?;
    let fmt_v = opt(args, 1);
    let fmt = fmt_v.and_then(Value::as_text).unwrap_or(DEFAULT_FORMAT);
    let (off, zl) = zone(cx, opt(args, 2))?;
    let labels = t.quick() | fmt_v.map_or(Labels::NONE, |v| v.labels) | zl;
    let micros = instant(cx, t)?;
    let p = parts(micros, off)
        .ok_or_else(|| raise_invalid(cx, "the instant is out of range", labels))?;
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        crate::work::add(1);
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(spec) = chars.next() else {
            return Err(raise_invalid(cx, "a format ends in `%`", labels));
        };
        let piece = match spec {
            'Y' => format!("{:04}", p.year),
            'm' => format!("{:02}", p.month),
            'd' => format!("{:02}", p.day),
            'e' => format!("{:2}", p.day),
            'H' => format!("{:02}", p.hour),
            'M' => format!("{:02}", p.minute),
            'S' => format!("{:02}", p.second),
            'f' => format!("{:06}", p.micro),
            'j' => format!("{:03}", p.yday),
            'y' => format!("{:02}", p.year.rem_euclid(100)),
            'a' => WEEKDAYS[usize::try_from(p.weekday - 1).unwrap_or(0)][..3].to_owned(),
            'A' => WEEKDAYS[usize::try_from(p.weekday - 1).unwrap_or(0)].to_owned(),
            'b' => MONTHS[usize::try_from(p.month - 1).unwrap_or(0)][..3].to_owned(),
            'B' => MONTHS[usize::try_from(p.month - 1).unwrap_or(0)].to_owned(),
            'z' => offset_text(off, false),
            'Z' => {
                if off == 0 {
                    "UTC".to_owned()
                } else {
                    offset_text(off, true)
                }
            }
            'F' => format!("{:04}-{:02}-{:02}", p.year, p.month, p.day),
            'T' => format!("{:02}:{:02}:{:02}", p.hour, p.minute, p.second),
            's' => micros.div_euclid(MICROS).to_string(),
            '%' => "%".to_owned(),
            other => {
                return Err(raise_invalid(
                    cx,
                    &format!("the format sequence `%{other}` is not supported"),
                    labels,
                ));
            }
        };
        out.push_str(&piece);
    }
    Value::new_text(cx.heap, out)
        .map(|v| v.with_labels(labels))
        .map_err(|f| cx.fault(f, labels))
}

/// Reads `n` digits (exactly, or up to `n` when `upto`).
fn digits(s: &[u8], at: &mut usize, n: usize, upto: bool) -> Option<i64> {
    let start = *at;
    while *at < s.len() && *at - start < n && s[*at].is_ascii_digit() {
        *at += 1;
    }
    let len = *at - start;
    if len == 0 || (!upto && len != n) {
        return None;
    }
    std::str::from_utf8(&s[start..*at]).ok()?.parse().ok()
}

/// The fields a format reads, from the epoch's date and midnight until it reads them.
struct Civil {
    y: i64,
    mo: i64,
    d: i64,
    h: i64,
    mi: i64,
    se: i64,
    us: i64,
    /// The zone's offset from UTC, in minutes.
    off: i64,
}

impl Civil {
    const EPOCH: Civil = Civil {
        y: 1970,
        mo: 1,
        d: 1,
        h: 0,
        mi: 0,
        se: 0,
        us: 0,
        off: 0,
    };

    /// The microseconds since the epoch, or `None` for a field out of range.
    fn micros(&self) -> Option<i64> {
        let Civil {
            y,
            mo,
            d,
            h,
            mi,
            se,
            us,
            off,
        } = *self;
        let dim = [
            31,
            if leap(y) { 29 } else { 28 },
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        if !(1..=12).contains(&mo)
            || d < 1
            || d > dim[usize::try_from(mo - 1).unwrap_or(0)]
            || h > 23
            || mi > 59
            || se > 60
        {
            return None;
        }
        let days = days_from_civil(y, mo, d);
        days.checked_mul(DAY)
            .and_then(|x| x.checked_add(((h * 60 + mi) * 60 + se) * MICROS + us))
            .and_then(|x| x.checked_sub(off * 60 * MICROS))
    }
}

/// Reads the directive `spec` at `at` in `s` into `civil`; `None` when the text does not match.
fn read_directive(s: &[u8], at: &mut usize, spec: char, civil: &mut Civil) -> Option<()> {
    match spec {
        'Y' => {
            let neg = s.get(*at) == Some(&b'-');
            if neg {
                *at += 1;
            }
            digits(s, at, 4, false).map(|v| civil.y = if neg { -v } else { v })
        }
        'm' => digits(s, at, 2, false).map(|v| civil.mo = v),
        'd' => digits(s, at, 2, false).map(|v| civil.d = v),
        'H' => digits(s, at, 2, false).map(|v| civil.h = v),
        'M' => digits(s, at, 2, false).map(|v| civil.mi = v),
        'S' => digits(s, at, 2, false).map(|v| civil.se = v),
        'f' => {
            let start = *at;
            digits(s, at, 9, true).map(|v| {
                let n = *at - start;
                civil.us = if n >= 6 {
                    v / 10i64.pow(u32::try_from(n - 6).unwrap_or(0))
                } else {
                    v * 10i64.pow(u32::try_from(6 - n).unwrap_or(0))
                };
            })
        }
        'z' => read_zone(s, at, civil),
        _ => {
            // `%%`
            if s.get(*at) == Some(&b'%') {
                *at += 1;
                Some(())
            } else {
                None
            }
        }
    }
}

/// A zone designator: `Z`, `+02:00` or `+0200`.
fn read_zone(s: &[u8], at: &mut usize, civil: &mut Civil) -> Option<()> {
    if s.get(*at) == Some(&b'Z') {
        *at += 1;
        civil.off = 0;
        return Some(());
    }
    let end = (*at + 6).min(s.len());
    let cand = std::str::from_utf8(&s[*at..end]).unwrap_or("");
    let take = if cand.len() >= 6 && cand.as_bytes()[3] == b':' {
        6
    } else {
        5
    };
    let piece = cand.get(..take.min(cand.len())).unwrap_or("");
    zone_offset(piece).map(|o| {
        *at += piece.len();
        civil.off = i64::from(o);
    })
}

/// Parses `text` with `fmt`: `Ok(None)` when it does not match, `Err` for a bad format.
fn parse_with(text: &str, fmt: &str) -> Result<Option<i64>, String> {
    let s = text.as_bytes();
    let f: Vec<char> = fmt.chars().collect();
    let mut at = 0usize;
    let mut civil = Civil::EPOCH;
    let mut i = 0;
    while i < f.len() {
        crate::work::add(1);
        let c = f[i];
        i += 1;
        if c != '%' {
            let mut buf = [0u8; 4];
            let lit = c.encode_utf8(&mut buf).as_bytes();
            if s.get(at..at + lit.len()) != Some(lit) {
                return Ok(None);
            }
            at += lit.len();
            continue;
        }
        let Some(&spec) = f.get(i) else {
            return Err("a format ends in `%`".to_owned());
        };
        i += 1;
        if !matches!(spec, 'Y' | 'm' | 'd' | 'H' | 'M' | 'S' | 'f' | 'z' | '%') {
            return Err(format!("the format sequence `%{spec}` is not supported"));
        }
        if read_directive(s, &mut at, spec, &mut civil).is_none() {
            return Ok(None);
        }
    }
    if at != s.len() {
        return Ok(None);
    }
    Ok(civil.micros())
}

pub(super) fn parse(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    let fmt_v = opt(args, 1);
    let fmt = fmt_v.and_then(Value::as_text).unwrap_or(DEFAULT_PARSE);
    let labels = s.labels | fmt_v.map_or(Labels::NONE, |v| v.labels);
    let text = s
        .as_text()
        .ok_or_else(|| raise_invalid(cx, "expected text", s.labels))?;
    match parse_with(text, fmt) {
        Err(m) => Err(raise_invalid(cx, &m, labels)),
        Ok(None) => Ok(Value::none().with_labels(labels)),
        Ok(Some(us)) => instant_value(cx, us, labels),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_round_trip() {
        for days in [-719_468, -1, 0, 1, 10_957, 19_723, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        // 2024-01-01 was a Monday.
        assert_eq!(parts(19_723 * DAY, 0).unwrap().weekday, 1);
    }

    #[test]
    fn zones_and_parsing() {
        assert_eq!(zone_offset("UTC"), Some(0));
        assert_eq!(zone_offset("+02:00"), Some(120));
        assert_eq!(zone_offset("-0530"), Some(-330));
        assert_eq!(zone_offset("Europe/Paris"), None);
        let t = parse_with("2024-03-01T12:30:00+01:00", DEFAULT_PARSE)
            .unwrap()
            .unwrap();
        assert_eq!(
            t,
            (days_from_civil(2024, 3, 1) * 86_400 + 11 * 3600 + 30 * 60) * MICROS
        );
        assert_eq!(
            parse_with("2024-02-30T00:00:00Z", DEFAULT_PARSE).unwrap(),
            None
        );
        assert!(parse_with("x", "%Q").is_err());
    }

    #[test]
    fn durations_show_briefly() {
        assert_eq!(show_duration(3_843 * MICROS), "1h 4m 3s");
        assert_eq!(show_duration(0), "0s");
        assert_eq!(show_duration(250_000), "250ms");
        assert_eq!(show_duration(1_500_000), "1.5s");
        assert_eq!(show_duration(-60 * MICROS), "-1m");
    }
}
