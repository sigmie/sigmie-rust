//! Date operands in a query support date math in addition to the mapping formats.
use chrono::{DateTime, FixedOffset};
use serde_json::{Value, json};

impl super::Field {
    /// Encode a timestamp for a mapped date or date-range bound.
    pub fn date_for_write(&self, value: &DateTime<FixedOffset>) -> Result<Value, String> {
        if !matches!(self.ty(), "date" | "date_nanos" | "date_range") {
            return Err(format!("Field {} is not a date or date range.", self.name));
        }
        let formats = self.mapping_options()["format"]
            .as_str()
            .unwrap_or("strict_date_optional_time");
        let is_datetime =
            self.kind() == "date_time" || (self.kind() == "date" && self.mapping_options()["meta"]["type"] != "date");
        let first = formats.split("||").next().unwrap_or("");
        let calendar = match first {
            "dd/MM/yyyy" | "dd/MM/uuuu" => Some("%d/%m/%Y"),
            "MM/dd/yyyy" => Some("%m/%d/%Y"),
            "yyyy/MM/dd" => Some("%Y/%m/%d"),
            "yyyy-MM-dd" | "uuuu-MM-dd" => Some("%Y-%m-%d"),
            "yyyy" | "uuuu" | "strict_year" => Some("%Y"),
            _ => None,
        };
        if let Some(pattern) = calendar {
            return Ok(json!(value.format(pattern).to_string()));
        }
        let accepts_iso = formats.split("||").any(|format| {
            matches!(
                format,
                "strict_date_optional_time" | "strict_date_optional_time_nanos" | "date_optional_time"
            ) || (!is_datetime && matches!(format, "date" | "strict_date" | "yyyy-MM-dd" | "uuuu-MM-dd"))
        });
        if !accepts_iso {
            match formats
                .split("||")
                .find(|format| matches!(*format, "epoch_second" | "epoch_millis"))
            {
                Some("epoch_millis") => return Ok(json!(value.timestamp_millis())),
                Some("epoch_second") => {
                    let seconds = value.timestamp();
                    let micros = value.timestamp_subsec_micros();
                    if micros == 0 {
                        return Ok(json!(seconds));
                    }
                    // Epoch seconds use a decimal string to preserve microseconds before and after 1970.
                    let total = i128::from(seconds) * 1_000_000 + i128::from(micros);
                    let sign = if total < 0 { "-" } else { "" };
                    let magnitude = total.abs();
                    return Ok(json!(format!(
                        "{sign}{}.{:06}",
                        magnitude / 1_000_000,
                        magnitude % 1_000_000
                    )));
                }
                _ => {}
            }
        }
        if is_datetime {
            Ok(json!(super::aggregation::date_string(*value)))
        } else {
            Ok(json!(value.format("%Y-%m-%d").to_string()))
        }
    }
}

pub(super) fn date_operand(value: &str, format: Option<&str>) -> bool {
    if let Some(math) = value.strip_prefix("now") {
        return date_math(math);
    }
    let (date, math) = value.split_once("||").unwrap_or((value, ""));
    date_math(math)
        && format
            .unwrap_or("strict_date_optional_time||epoch_millis")
            .split("||")
            .any(|fmt| match fmt {
                "epoch_millis" | "epoch_second" => epoch(date, fmt == "epoch_second").is_some(),
                "strict_date_optional_time"
                | "strict_date_optional_time_nanos"
                | "date_optional_time"
                | "strict_date"
                | "date" => iso(date),
                "yyyy-MM-dd" | "uuuu-MM-dd" | "strict_year_month_day" => date.len() == 10 && iso(date),
                "yyyy" | "uuuu" | "strict_year" => date.len() == 4 && iso(date),
                "dd/MM/yyyy" | "dd/MM/uuuu" | "MM/dd/yyyy" | "yyyy/MM/dd" => {
                    let v: Vec<_> = date.split('/').collect();
                    if v.len() != 3 {
                        return false;
                    }
                    let (y, m, d) = match fmt {
                        "MM/dd/yyyy" => (v[2], v[0], v[1]),
                        "yyyy/MM/dd" => (v[0], v[1], v[2]),
                        _ => (v[2], v[1], v[0]),
                    };
                    (y.len() == 4 || y.starts_with(['+', '-'])) && iso(&format!("{y}-{m}-{d}"))
                }
                _ => false,
            })
}
fn date_math(s: &str) -> bool {
    let mut chars = s.chars().peekable();
    while let Some(op) = chars.next() {
        if !matches!(op, '+' | '-' | '/') {
            return false;
        }
        let mut count = String::new();
        while chars.peek().is_some_and(char::is_ascii_digit) {
            count.push(chars.next().unwrap());
        }
        if op == '/' && !count.is_empty() && count != "1" {
            return false;
        }
        if !matches!(chars.next(), Some('y' | 'M' | 'w' | 'd' | 'h' | 'H' | 'm' | 's')) {
            return false;
        }
    }
    true
}
fn number(s: &str, width: usize) -> Option<u32> {
    (s.len() == width && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}
fn iso(s: &str) -> bool {
    let (date, time) = s.split_once('T').map_or((s, None), |(d, t)| (d, Some(t)));
    let unsigned = date.trim_start_matches(['-', '+']);
    let mut pieces = unsigned.split('-');
    let year = pieces.next().unwrap_or("");
    if year.len() < 4 || !year.bytes().all(|b| b.is_ascii_digit()) || year.len() > 9 {
        return false;
    }
    let y = year.parse::<u32>().unwrap_or(0);
    if let Some(month) = pieces.next() {
        let Some(m) = number(month, 2).filter(|m| (1..=12).contains(m)) else {
            return false;
        };
        if let Some(day) = pieces.next() {
            let max = match m {
                2 => 28 + u32::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            if !number(day, 2).is_some_and(|d| d >= 1 && d <= max) || pieces.next().is_some() {
                return false;
            }
        } else if time.is_some() {
            return false;
        }
    } else if time.is_some() {
        return false;
    }
    let Some(time) = time else {
        return true;
    };
    let clock = if let Some(c) = time.strip_suffix('Z') {
        c
    } else if let Some(i) = time.find(['+', '-']) {
        let (c, o) = time.split_at(i);
        let offset = o[1..].replace(':', "");
        let (Some(h), Some(m)) = (
            offset.get(..2).and_then(|s| number(s, 2)),
            match offset.len() {
                2 => Some(0),
                4 => number(&offset[2..], 2),
                _ => None,
            },
        ) else {
            return false;
        };
        if h > 18 || m > 59 || h == 18 && m != 0 {
            return false;
        }
        c
    } else {
        time
    };
    let (hms, fraction) = clock
        .split_once(['.', ','])
        .map_or((clock, None), |(c, f)| (c, Some(f)));
    let parts: Vec<_> = hms.split(':').collect();
    !parts.is_empty()
        && parts.len() <= 3
        && parts
            .iter()
            .enumerate()
            .all(|(i, s)| number(s, 2).is_some_and(|n| n <= if i == 0 { 23 } else { 59 }))
        && fraction
            .is_none_or(|f| parts.len() == 3 && !f.is_empty() && f.len() <= 9 && f.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn epoch(text: &str, seconds: bool) -> Option<i64> {
    let negative = text.starts_with('-');
    let magnitude = text.strip_prefix('-').unwrap_or(text);
    let (whole, frac) = magnitude.split_once('.').unwrap_or((magnitude, ""));
    if whole.is_empty()
        || whole.len() > 19
        || frac.len() > if seconds { 9 } else { 6 }
        || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole = whole.parse::<i128>().ok()?;
    let (millis, sub) = if seconds {
        let mut fraction = frac.to_owned();
        fraction.push_str("000");
        (
            whole * 1000 + fraction[..3].parse::<i128>().ok()?,
            frac.get(3..).unwrap_or(""),
        )
    } else {
        (whole, frac)
    };
    if (!negative || !seconds) && millis > i64::MAX as i128 {
        return None;
    }
    i64::try_from(if negative {
        -millis - i128::from(sub.bytes().any(|b| b != b'0'))
    } else {
        millis
    })
    .ok()
}
/// Gregorian days since 1970-01-01. The March-based year makes leap day its last day.
pub(super) fn start_of_day(s: &str) -> Option<i64> {
    if !iso(s) {
        return None;
    }
    let mut parts = s.trim_start_matches('-').split('-');
    let mut y = parts.next()?.parse::<i64>().ok()?;
    let m = parts.next()?.parse::<i64>().ok()?;
    let d = parts.next()?.parse::<i64>().ok()?;
    if s.starts_with('-') {
        y = -y;
    }
    y -= i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yr = y.rem_euclid(400);
    let day = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    (era * 146097 + yr * 365 + yr / 4 - yr / 100 + day - 719468).checked_mul(86_400_000)
}
