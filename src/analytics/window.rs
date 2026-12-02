use std::borrow::Cow;

use super::{Period, date_format};
use crate::search::Properties;
use chrono::{DateTime, Datelike, Duration, FixedOffset, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

mod custom;
pub use custom::CustomWindowFormat;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WindowFormat {
    #[default]
    Iso,
    Date,
    Milliseconds,
    UnixSeconds,
    /// PHP-style date text interpreted by the timeline field's mapping.
    Custom(CustomWindowFormat),
}

impl WindowFormat {
    /// Select a PHP-style window pattern such as `r"d/m/Y \a\t H:i:s.v O"`.
    ///
    /// Uses PHP `DateTimeInterface::format` tokens. Escape literal tokens with a backslash.
    /// The field mapping must accept the rendered text.
    pub fn custom(pattern: &str) -> Result<Self, String> {
        match pattern {
            r"Y-m-d\TH:i:sP" => Ok(Self::Iso),
            "U" => Ok(Self::UnixSeconds),
            _ => CustomWindowFormat::parse(pattern).map(Self::Custom),
        }
    }
}

#[derive(Debug, Clone)]
enum TimeZoneSetting {
    Iana(Tz),
    Fixed(FixedOffset, String),
    CalendarDays,
}

/// An inclusive start and exclusive end shared by widgets and document hits.
#[derive(Debug, Clone)]
pub struct AnalyticsWindow {
    from: DateTime<FixedOffset>,
    to: DateTime<FixedOffset>,
    previous: DateTime<FixedOffset>,
    named: Option<(Period, DateTime<Utc>)>,
    time_zone: Option<TimeZoneSetting>,
    pub format: WindowFormat,
}

impl Default for AnalyticsWindow {
    fn default() -> Self {
        Self::ending_at(DateTime::<Utc>::from(std::time::SystemTime::now()).fixed_offset())
            .expect("current time has a preceding 30-day window")
    }
}

impl AnalyticsWindow {
    pub fn new(from: DateTime<FixedOffset>, to: DateTime<FixedOffset>) -> Result<Self, String> {
        if to <= from {
            return Err("Analytics window end must be after its start.".into());
        }
        let previous = from
            .checked_sub_signed(to - from)
            .ok_or("Analytics comparison window is out of range.")?;
        Ok(Self {
            from,
            to,
            previous,
            named: None,
            time_zone: None,
            format: WindowFormat::Iso,
        })
    }

    pub fn ending_at(to: DateTime<FixedOffset>) -> Result<Self, String> {
        Self::new(
            to.checked_sub_signed(Duration::days(30))
                .ok_or("Analytics window is out of range.")?,
            to,
        )
    }

    pub fn set_from(&mut self, from: DateTime<FixedOffset>) -> Result<(), String> {
        self.set_bounds(from, self.to)
    }

    pub fn set_to(&mut self, to: DateTime<FixedOffset>) -> Result<(), String> {
        self.set_bounds(self.from, to)
    }

    pub fn set_bounds(&mut self, from: DateTime<FixedOffset>, to: DateTime<FixedOffset>) -> Result<(), String> {
        *self = Self {
            format: self.format.clone(),
            time_zone: self.time_zone.clone(),
            ..Self::new(from, to)?
        };
        Ok(())
    }

    pub fn range_at(&mut self, period: Period, now: DateTime<Tz>) -> Result<(), String> {
        let (from, to) = period.resolve(now).ok_or("Invalid analytics period.")?;
        let previous = period
            .previous_start(from, to)
            .ok_or("Analytics comparison window is out of range.")?;
        *self = Self {
            from: from.fixed_offset(),
            to: to.fixed_offset(),
            previous: previous.fixed_offset(),
            named: Some((period, now.to_utc())),
            time_zone: Some(TimeZoneSetting::Iana(now.timezone())),
            format: self.format.clone(),
        };
        Ok(())
    }

    /// Align calendar buckets and named periods to an IANA timezone.
    pub fn timezone(&mut self, zone: Tz) -> Result<(), String> {
        if let Some((period, now)) = self.named {
            return self.range_at(period, now.with_timezone(&zone));
        }
        self.from = self.from.with_timezone(&zone).fixed_offset();
        self.to = self.to.with_timezone(&zone).fixed_offset();
        self.previous = self.previous.with_timezone(&zone).fixed_offset();
        self.time_zone = Some(TimeZoneSetting::Iana(zone));
        Ok(())
    }

    pub fn timezone_offset(&mut self, offset: FixedOffset) -> Result<(), String> {
        if let Some((period, now)) = self.named {
            let clock = chrono_tz::UTC.from_utc_datetime(&now.with_timezone(&offset).naive_local());
            self.range_at(period, clock)?;
            let local = |value: DateTime<FixedOffset>| {
                offset
                    .from_local_datetime(&value.naive_local())
                    .single()
                    .ok_or("Analytics window is out of range.")
            };
            self.from = local(self.from)?;
            self.to = local(self.to)?;
            self.previous = local(self.previous)?;
            self.named = Some((period, now));
        } else {
            self.from = self.from.with_timezone(&offset);
            self.to = self.to.with_timezone(&offset);
            self.previous = self.previous.with_timezone(&offset);
        }
        self.time_zone = Some(TimeZoneSetting::Fixed(offset, offset.to_string()));
        Ok(())
    }

    pub(super) fn time_zone(&self) -> Option<&str> {
        match self.time_zone.as_ref()? {
            TimeZoneSetting::Iana(zone) => Some(zone.name()),
            TimeZoneSetting::Fixed(_, name) => Some(name),
            TimeZoneSetting::CalendarDays => None,
        }
    }

    /// A calendar day is stored as UTC midnight, so compare its local date on the UTC timeline.
    pub(super) fn on_timeline(&self, calendar_day: bool) -> Cow<'_, Self> {
        if !calendar_day {
            return Cow::Borrowed(self);
        }
        let civil = |bound: DateTime<FixedOffset>| {
            let local = match self.time_zone.as_ref() {
                Some(TimeZoneSetting::Iana(zone)) => bound.with_timezone(zone).naive_local(),
                Some(TimeZoneSetting::Fixed(zone, _)) => bound.with_timezone(zone).naive_local(),
                _ => bound.naive_utc(),
            };
            local.and_utc().fixed_offset()
        };
        let (from, to) = (civil(self.from), civil(self.to));
        let previous = match self.named {
            Some((period, _)) => period
                .previous_start(from.with_timezone(&chrono_tz::UTC), to.with_timezone(&chrono_tz::UTC))
                .map(|date| date.fixed_offset()),
            None => from.checked_sub_signed(to - from),
        };
        Cow::Owned(Self {
            from,
            to,
            previous: previous.unwrap_or_else(|| civil(self.previous)),
            time_zone: Some(TimeZoneSetting::CalendarDays),
            ..self.clone()
        })
    }

    pub fn previous_start(&self) -> DateTime<FixedOffset> {
        self.bound(self.previous)
    }

    pub fn bounds(&self) -> (DateTime<FixedOffset>, DateTime<FixedOffset>) {
        (self.bound(self.from), self.bound(self.to))
    }

    fn named_zone(&self) -> Option<Tz> {
        match self.time_zone {
            Some(TimeZoneSetting::Iana(zone)) => Some(zone),
            Some(TimeZoneSetting::CalendarDays) => Some(chrono_tz::UTC),
            _ => None,
        }
    }

    fn bound(&self, value: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
        if let WindowFormat::Custom(format) = &self.format {
            return format.bound(value, self.named_zone());
        }
        if self.format == WindowFormat::UnixSeconds {
            return DateTime::from_timestamp(value.timestamp(), 0).unwrap().fixed_offset();
        }
        if self.format == WindowFormat::Date {
            return value
                .date_naive()
                .and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .fixed_offset();
        }
        value
    }

    fn text(&self, date: DateTime<FixedOffset>) -> String {
        if !(0..=9999).contains(&date.year()) && matches!(self.format, WindowFormat::Iso | WindowFormat::Milliseconds) {
            return super::date_string(date);
        }
        match &self.format {
            WindowFormat::Date => date.date_naive().to_string(),
            WindowFormat::UnixSeconds => date.timestamp().to_string(),
            WindowFormat::Custom(format) => format.text(date, self.named_zone()),
            _ => {
                let precision = if self.format == WindowFormat::Milliseconds {
                    SecondsFormat::Millis
                } else {
                    SecondsFormat::AutoSi
                };
                let offset = date.offset().local_minus_utc();
                if offset % 60 != 0 || offset.abs() > 18 * 3600 {
                    date.to_utc().to_rfc3339_opts(precision, false)
                } else {
                    date.to_rfc3339_opts(precision, false)
                }
            }
        }
    }

    pub fn range_query(&self, field: &str) -> Value {
        self.query(field, self.from, self.to)
    }

    pub fn previous_query(&self, field: &str) -> Value {
        self.query(field, self.previous, self.from)
    }

    pub(super) fn previous_duration_query(&self, field: &str) -> Result<Value, String> {
        let previous = self
            .from
            .checked_sub_signed(self.to - self.from)
            .ok_or("Analytics comparison window is out of range.")?;
        let previous = match self.time_zone {
            Some(TimeZoneSetting::Iana(zone)) => previous.with_timezone(&zone).fixed_offset(),
            _ => previous,
        };
        Ok(self.query(field, previous, self.from))
    }

    fn query(&self, field: &str, from: DateTime<FixedOffset>, to: DateTime<FixedOffset>) -> Value {
        let (from, to) = (self.text(from), self.text(to));
        let mut range = json!({"gte":from,"lt":to});
        if !matches!(self.format, WindowFormat::UnixSeconds | WindowFormat::Custom(_)) {
            let (a, b) = (date_format(&from), date_format(&to));
            range["format"] = if a == b { json!(a) } else { json!(format!("{a}||{b}")) };
        }
        json!({"range":{field:range}})
    }
}

pub(super) fn holds_calendar_days(properties: &Properties, field: &str) -> bool {
    properties
        .resolve(field)
        .is_some_and(|(field, _)| field.mapping_options()["meta"]["type"] == "date")
}
