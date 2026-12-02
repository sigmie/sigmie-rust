use chrono::{
    DateTime, Datelike, Duration, FixedOffset, LocalResult, Month, NaiveDate, NaiveDateTime, Offset, TimeZone,
    Timelike, Weekday,
};
use chrono_tz::{GapInfo, OffsetComponents, Tz};

#[derive(Default)]
enum Zone {
    #[default]
    Utc,
    Offset(i32),
    Named(Tz),
}

struct Fields {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    micros: u32,
}

impl Default for Fields {
    fn default() -> Self {
        Self {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            micros: 0,
        }
    }
}

impl Fields {
    fn local(&self) -> Option<NaiveDateTime> {
        // PHP accepts overflowing calendar and clock fields with a warning.
        let month = self.month as i32 - 1;
        NaiveDate::from_ymd_opt(
            self.year.checked_add(month.div_euclid(12))?,
            month.rem_euclid(12) as u32 + 1,
            1,
        )?
        .and_hms_micro_opt(0, 0, 0, self.micros)?
        .checked_add_signed(
            Duration::days(i64::from(self.day) - 1)
                + Duration::hours(i64::from(self.hour))
                + Duration::minutes(i64::from(self.minute))
                + Duration::seconds(i64::from(self.second)),
        )
    }

    fn set(&mut self, local: NaiveDateTime) {
        self.year = local.year();
        self.month = local.month();
        self.day = local.day();
        self.hour = local.hour();
        self.minute = local.minute();
        self.second = local.second();
        self.micros = local.nanosecond() / 1000;
    }
}

/// Read the rendered text with PHP's `createFromFormat('!' . $pattern, ..., UTC)` rules.
/// Format and parse tokens differ. The parser reads adjacent digits greedily and applies
/// reset, timezone, and trailing-text directives even when they render as literal text.
pub(super) fn bound(pattern: &str, text: &str) -> Option<DateTime<FixedOffset>> {
    let mut input = Input(text.as_bytes());
    let mut tokens = pattern.bytes();
    let mut fields = Fields::default();
    let mut weekday: Option<Weekday> = None;
    let mut zone = Zone::Utc;
    // Timelib's unset DST flag is truthy until an offset or abbreviation supplies a value.
    let mut daylight = true;
    let mut allow_trailing = false;
    while let Some(token) = tokens.next() {
        if input.0.is_empty() && !matches!(token, b'!' | b'|' | b'+') {
            return None;
        }
        match token {
            b'Y' => fields.year = input.number(4, 1)? as i32,
            b'y' => {
                let year = input.number(2, 1)? as i32;
                fields.year = if year < 70 { 2000 + year } else { 1900 + year };
            }
            b'x' | b'X' => fields.year = input.signed(19)?.try_into().ok()?,
            b'm' | b'n' => fields.month = input.number(2, 1)?,
            b'M' | b'F' => {
                let month: Month = input.word(u8::is_ascii_alphabetic)?.parse().ok()?;
                fields.month = month.number_from_month();
            }
            b'd' | b'j' => fields.day = input.number(2, 1)?,
            b'D' | b'l' => {
                weekday = Some(input.word(|byte| !b" ,\t;:/.-()".contains(byte))?.parse().ok()?);
            }
            b'S' => {
                if input.0.get(..2).is_some_and(|suffix| {
                    [b"st", b"nd", b"rd", b"th"]
                        .iter()
                        .any(|expected| suffix.eq_ignore_ascii_case(*expected))
                }) {
                    input.0 = &input.0[2..];
                }
            }
            b'z' => {
                fields.month = 1;
                fields.day = input.number(3, 1)? + 1;
                fields.set(fields.local()?);
            }
            b'H' | b'G' | b'h' | b'g' => {
                fields.hour = input.number(2, 1)?;
                if matches!(token, b'h' | b'g') && fields.hour > 12 {
                    return None;
                }
            }
            b'a' | b'A' => {
                while input.0.first().is_some_and(|byte| !b"AaPp".contains(byte)) {
                    input.byte()?;
                }
                let pm = matches!(input.byte()?, b'p' | b'P');
                if !matches!(input.byte()?, b'm' | b'M') {
                    return None;
                }
                fields.hour = match (fields.hour, pm) {
                    (12, false) => 0,
                    (hour, true) if hour != 12 => hour + 12,
                    (hour, _) => hour,
                };
            }
            b'i' => fields.minute = input.number(2, 2)?,
            b's' => fields.second = input.number(2, 2)?,
            b'v' | b'u' => {
                let max = if token == b'v' { 3 } else { 6 };
                let digits = input.digits(max);
                fields.micros = digits.parse::<u32>().ok()? * 10_u32.pow(6 - digits.len() as u32);
            }
            b'U' => {
                let epoch = DateTime::from_timestamp(input.signed(24)?, fields.micros * 1000)?;
                fields.set(epoch.naive_utc());
                zone = Zone::Utc;
                daylight = false;
            }
            b'e' | b'T' | b'O' | b'P' | b'p' => zone = input.zone(&mut daylight)?,
            b'!' => fields = Fields::default(),
            b'|' => {}
            b'+' => allow_trailing = true,
            b'?' => {
                input.byte()?;
            }
            b'*' => {
                input.byte()?;
                input.take_while(|byte| !b" \t.,:;/-0123456789".contains(byte), usize::MAX);
            }
            b'#' => {
                if !b";:/.,-()".contains(&input.byte()?) {
                    return None;
                }
            }
            b' ' => input.spaces(),
            b'\\' => input.literal(tokens.next()?)?,
            literal => input.literal(literal)?,
        }
    }
    if !input.0.is_empty() && !allow_trailing {
        return None;
    }

    let mut local = fields.local()?;
    if let Some(weekday) = weekday {
        let days = i64::from(weekday.num_days_from_monday()) - i64::from(local.weekday().num_days_from_monday());
        local = local.checked_add_signed(Duration::days(days.rem_euclid(7)))?;
    }
    match zone {
        Zone::Utc => Some(local.and_utc().fixed_offset()),
        Zone::Offset(seconds) => FixedOffset::east_opt(seconds)?.from_local_datetime(&local).single(),
        Zone::Named(zone) => match zone.from_local_datetime(&local) {
            LocalResult::Single(date) => Some(date.fixed_offset()),
            LocalResult::Ambiguous(first, second) => {
                // PHP probes the wall clock as UTC, then probes again after subtracting that offset.
                // When both agree, timelib can look two hours across the transition using its DST flag.
                let reference = zone.offset_from_utc_datetime(&local);
                let seconds = reference.fix().local_minus_utc();
                let probe = local.checked_sub_signed(Duration::seconds(i64::from(seconds)))?;
                let mut offset = zone.offset_from_utc_datetime(&probe);
                if offset == reference {
                    let is_dst = !reference.dst_offset().is_zero();
                    if seconds >= 0 && daylight && !is_dst {
                        let earlier = probe.checked_sub_signed(Duration::hours(2))?;
                        if zone.offset_from_utc_datetime(&earlier) == *first.offset() {
                            offset = *first.offset();
                        }
                    } else if seconds <= 0 && is_dst && !daylight {
                        let later = probe.checked_add_signed(Duration::hours(2))?;
                        if zone.offset_from_utc_datetime(&later) == *second.offset() {
                            offset = *second.offset();
                        }
                    }
                }
                Some(if *second.offset() == offset { second } else { first }.fixed_offset())
            }
            LocalResult::None => {
                let (_, before) = GapInfo::new(&local, &zone)?.begin?;
                let utc = before.fix().from_local_datetime(&local).single()?.naive_utc();
                Some(zone.from_utc_datetime(&utc).fixed_offset())
            }
        },
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (byte, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*byte)
    }

    fn literal(&mut self, byte: u8) -> Option<()> {
        (self.byte()? == byte).then_some(())
    }

    fn take_while(&mut self, mut test: impl FnMut(&u8) -> bool, max: usize) -> &'a [u8] {
        let length = self.0.iter().take(max).take_while(|byte| test(byte)).count();
        let (prefix, rest) = self.0.split_at(length);
        self.0 = rest;
        prefix
    }

    fn digits(&mut self, max: usize) -> &'a str {
        std::str::from_utf8(self.take_while(u8::is_ascii_digit, max)).unwrap()
    }

    fn number(&mut self, max: usize, min: usize) -> Option<u32> {
        let digits = self.digits(max);
        (digits.len() >= min).then_some(())?;
        digits.parse().ok()
    }

    fn signed(&mut self, max: usize) -> Option<i64> {
        if !self
            .0
            .first()
            .is_some_and(|byte| byte.is_ascii_digit() || b"+-".contains(byte))
        {
            return None;
        }
        let signs = self.take_while(|byte| b"+-".contains(byte), usize::MAX);
        let negative = signs.iter().filter(|&&byte| byte == b'-').count() % 2 != 0;
        self.take_while(|byte| !byte.is_ascii_digit(), usize::MAX);
        let magnitude: u64 = self.digits(max).parse().ok()?;
        if negative {
            i64::try_from(-i128::from(magnitude)).ok()
        } else {
            magnitude.try_into().ok()
        }
    }

    fn word(&mut self, test: impl FnMut(&u8) -> bool) -> Option<&'a str> {
        std::str::from_utf8(self.take_while(test, usize::MAX)).ok()
    }

    fn spaces(&mut self) {
        while let Some(length) = [b" ".as_slice(), b"\t", "\u{a0}".as_bytes(), "\u{202f}".as_bytes()]
            .into_iter()
            .find_map(|space| self.0.starts_with(space).then_some(space.len()))
        {
            self.0 = &self.0[length..];
        }
    }

    fn zone(&mut self, daylight: &mut bool) -> Option<Zone> {
        let prefix = self.take_while(|byte| b" \t(".contains(byte), usize::MAX);
        if self.0.starts_with(b"GMT+") || self.0.starts_with(b"GMT-") {
            self.0 = &self.0[3..];
        }
        let zone = if let Some(&sign @ (b'+' | b'-')) = self.0.first() {
            self.byte()?;
            let digits = self.word(|byte| byte.is_ascii_digit() || *byte == b':')?;
            let (hours, minutes, seconds): (i32, i32, i32) = match digits.split_once(':') {
                Some((hours, rest)) => match rest.split_once(':') {
                    Some((minutes, seconds)) if digits.len() == 8 => {
                        (hours.parse().ok()?, minutes.parse().ok()?, seconds.parse().ok()?)
                    }
                    None if (3..=5).contains(&digits.len()) => (hours.parse().ok()?, rest.parse().ok()?, 0),
                    _ => return None,
                },
                None => match digits.len() {
                    1 | 2 => (digits.parse().ok()?, 0, 0),
                    4 => (digits[..2].parse().ok()?, digits[2..].parse().ok()?, 0),
                    6 => (
                        digits[..2].parse().ok()?,
                        digits[2..4].parse().ok()?,
                        digits[4..].parse().ok()?,
                    ),
                    _ => return None,
                },
            };
            let seconds = hours * 3600 + minutes * 60 + seconds;
            *daylight = false;
            Zone::Offset(if sign == b'-' { -seconds } else { seconds })
        } else {
            let name = self.word(|byte| byte.is_ascii_alphanumeric() || b"/_-+".contains(byte))?;
            // PHP's abbreviation table takes precedence over zone IDs such as CET.
            if let Some((seconds, dst)) = include_str!("php-zone-abbreviations.tsv").lines().find_map(|entry| {
                let (abbr, info) = entry.split_once('\t')?;
                let (seconds, dst) = info.split_once('\t')?;
                abbr.eq_ignore_ascii_case(name).then_some((seconds, dst))
            }) {
                *daylight = dst == "1";
                Zone::Offset(seconds.parse().ok()?)
            } else {
                Zone::Named(name.parse().ok()?)
            }
        };
        for _ in prefix.iter().filter(|&&byte| byte == b'(') {
            if self.0.first() == Some(&b')') {
                self.byte()?;
            }
        }
        Some(zone)
    }
}
