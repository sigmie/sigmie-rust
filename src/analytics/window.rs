use super::{Period, date_format};
use chrono::{DateTime, Datelike, Duration, FixedOffset, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowFormat {
    #[default]
    Iso,
    Date,
    Milliseconds,
    UnixSeconds,
}

/// An inclusive start and exclusive end shared by widgets and document hits.
#[derive(Debug, Clone)]
pub struct AnalyticsWindow {
    from: DateTime<FixedOffset>,
    to: DateTime<FixedOffset>,
    previous: DateTime<FixedOffset>,
    named: Option<(Period, DateTime<Utc>)>,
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

    pub fn set_bounds(
        &mut self,
        from: DateTime<FixedOffset>,
        to: DateTime<FixedOffset>,
    ) -> Result<(), String> {
        *self = Self {
            format: self.format,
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
            format: self.format,
        };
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
        Ok(())
    }

    pub fn previous_start(&self) -> DateTime<FixedOffset> {
        self.bound(self.previous)
    }

    pub fn bounds(&self) -> (DateTime<FixedOffset>, DateTime<FixedOffset>) {
        (self.bound(self.from), self.bound(self.to))
    }

    fn bound(&self, value: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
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
        if !(0..=9999).contains(&date.year()) && matches!(self.format,WindowFormat::Iso|WindowFormat::Milliseconds) {
            return super::date_string(date);
        }
        match self.format {
            WindowFormat::Date => date.date_naive().to_string(),
            WindowFormat::UnixSeconds => date.timestamp().to_string(),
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

    fn query(&self, field: &str, from: DateTime<FixedOffset>, to: DateTime<FixedOffset>) -> Value {
        let (from, to) = (self.text(from), self.text(to));
        let mut range = json!({"gte":from,"lt":to});
        if self.format != WindowFormat::UnixSeconds {
            let (a, b) = (date_format(&from), date_format(&to));
            range["format"] = if a == b {
                json!(a)
            } else {
                json!(format!("{a}||{b}"))
            };
        }
        json!({"range":{field:range}})
    }
}
