use std::fmt::Write as _;

use chrono::{DateTime, Datelike, FixedOffset, Offset, TimeZone, Timelike};
use chrono_tz::{OffsetComponents, OffsetName, Tz, TzOffset};

mod parse;

const ATOM: &str = r"Y-m-d\TH:i:sP";
const RFC2822: &str = "D, d M Y H:i:s O";

/// A PHP-style pattern for rendering range bounds and resolving histogram instants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomWindowFormat(String);

impl CustomWindowFormat {
    pub(super) fn parse(pattern: &str) -> Result<Self, String> {
        if pattern.contains('\0') {
            return Err("The analytics window format cannot contain a NUL character.".into());
        }
        let trailing_escapes = pattern.bytes().rev().take_while(|&byte| byte == b'\\').count();
        if trailing_escapes % 2 != 0 {
            return Err("Incomplete escape in analytics window format.".into());
        }
        Ok(Self(pattern.into()))
    }

    pub(super) fn text(&self, date: DateTime<FixedOffset>, zone: Option<Tz>) -> String {
        let offset = date.offset().local_minus_utc();
        let kind = zone.map(|zone| zone.offset_from_utc_datetime(&date.naive_utc()));
        let kind = kind.as_ref().filter(|kind| kind.fix() == *date.offset());
        let abbreviation = match kind {
            Some(kind) => kind.to_string(),
            None => format!("GMT{}", offset_text(offset, false)),
        };

        let mut text = String::new();
        render(&self.0, date, kind, &abbreviation, &mut text);
        text
    }

    pub(super) fn bound(&self, date: DateTime<FixedOffset>, zone: Option<Tz>) -> DateTime<FixedOffset> {
        let pattern = match self.0.as_str() {
            "c" => ATOM,
            "r" => RFC2822,
            pattern => pattern,
        };
        parse::bound(pattern, &self.text(date, zone)).unwrap_or(date)
    }
}

fn offset_text(seconds: i32, colon: bool) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.unsigned_abs() / 60;
    let separator = if colon { ":" } else { "" };
    format!("{sign}{:02}{separator}{:02}", minutes / 60, minutes % 60)
}

fn render(pattern: &str, date: DateTime<FixedOffset>, zone: Option<&TzOffset>, abbreviation: &str, text: &mut String) {
    let year = date.year();
    let offset = date.offset().local_minus_utc();
    let hour12 = date.hour12().1;
    let mut tokens = pattern.chars();
    while let Some(token) = tokens.next() {
        let result = match token {
            // In the composite tokens PHP counts the sign in the four-character year width.
            'c' => write!(
                text,
                "{year:04}-{}{}",
                date.format("%m-%dT%H:%M:%S"),
                offset_text(offset, true)
            ),
            'r' => write!(
                text,
                "{} {year:04} {} {}",
                date.format("%a, %d %b"),
                date.format("%H:%M:%S"),
                offset_text(offset, false),
            ),
            'Y' | 'x' | 'X' => {
                let sign = if year < 0 {
                    "-"
                } else if token == 'X' || (token == 'x' && year >= 10000) {
                    "+"
                } else {
                    ""
                };
                write!(text, "{sign}{:04}", year.unsigned_abs())
            }
            'y' => write!(text, "{:02}", year % 100),
            'o' => write!(text, "{}", date.iso_week().year()),
            'W' => write!(text, "{:02}", date.iso_week().week()),
            'z' => write!(text, "{}", date.ordinal0()),
            'w' => write!(text, "{}", date.weekday().num_days_from_sunday()),
            'N' => write!(text, "{}", date.weekday().number_from_monday()),
            'L' => write!(text, "{}", u8::from(date.date_naive().leap_year())),
            't' => write!(
                text,
                "{}",
                match date.month() {
                    2 => 28 + u8::from(date.date_naive().leap_year()),
                    4 | 6 | 9 | 11 => 30,
                    _ => 31,
                }
            ),
            'S' => text.write_str(match date.day() {
                1 | 21 | 31 => "st",
                2 | 22 => "nd",
                3 | 23 => "rd",
                _ => "th",
            }),
            'e' => match zone {
                Some(zone) => text.write_str(zone.tz_id()),
                None => write!(text, "{}", date.offset()),
            },
            'I' => write!(
                text,
                "{}",
                u8::from(zone.is_some_and(|zone| !zone.dst_offset().is_zero()))
            ),
            'p' if matches!(abbreviation, "UTC" | "Z" | "GMT+0000") => text.write_char('Z'),
            'O' | 'P' | 'p' => text.write_str(&offset_text(offset, token != 'O')),
            'T' => text.write_str(abbreviation),
            'Z' => write!(text, "{offset}"),
            'B' => write!(text, "{:03}", (date.timestamp() + 3600).rem_euclid(86400) * 10 / 864),
            'g' => write!(text, "{hour12}"),
            'h' => write!(text, "{hour12:02}"),
            'U' => write!(text, "{}", date.timestamp()),
            '\\' => text.write_char(tokens.next().unwrap()),
            token => {
                let item = match token {
                    'd' => "%d",
                    'j' => "%-d",
                    'D' => "%a",
                    'l' => "%A",
                    'm' => "%m",
                    'n' => "%-m",
                    'M' => "%b",
                    'F' => "%B",
                    'G' => "%-H",
                    'H' => "%H",
                    'i' => "%M",
                    's' => "%S",
                    'a' => "%P",
                    'A' => "%p",
                    'u' => "%6f",
                    'v' => "%3f",
                    literal => {
                        text.push(literal);
                        continue;
                    }
                };
                write!(text, "{}", date.format(item))
            }
        };
        result.unwrap();
    }
}
