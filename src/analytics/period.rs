use chrono::{DateTime, Datelike, Days, Months, NaiveDate, TimeZone};
use chrono_tz::{GapInfo, Tz};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Period {
    Today,
    Yesterday,
    ThisWeek,
    LastWeek,
    ThisMonth,
    LastMonth,
    ThisQuarter,
    LastQuarter,
    ThisYear,
    LastYear,
    Last7Days,
    Last30Days,
    Last90Days,
}

impl Period {
    /// Return the preceding calendar period, or an equal elapsed duration for rolling windows.
    pub fn previous_start(self, from: DateTime<Tz>, to: DateTime<Tz>) -> Option<DateTime<Tz>> {
        use Period::*;
        let prior = match self {
            ThisWeek | LastWeek => Some(ThisWeek),
            ThisMonth | LastMonth => Some(ThisMonth),
            ThisQuarter | LastQuarter => Some(ThisQuarter),
            ThisYear | LastYear => Some(ThisYear),
            _ => None,
        };
        if let Some(period) = prior {
            let previous_day = from.checked_sub_signed(chrono::Duration::nanoseconds(1))?;
            Some(period.resolve(previous_day)?.0)
        } else {
            from.checked_sub_signed(to - from)
        }
    }

    /// Resolve both local calendar boundaries separately, including at a timezone transition.
    pub fn resolve(self, now: DateTime<Tz>) -> Option<(DateTime<Tz>, DateTime<Tz>)> {
        use Period::*;
        let day = now.date_naive();
        let bounds = match self {
            Today => (day, day.succ_opt()?),
            Yesterday => (day.pred_opt()?, day),
            Last7Days | Last30Days | Last90Days => {
                let days = match self {
                    Last7Days => 6,
                    Last30Days => 29,
                    _ => 89,
                };
                (day.checked_sub_days(Days::new(days))?, day.succ_opt()?)
            }
            ThisWeek | LastWeek => {
                let monday = day.checked_sub_days(Days::new(day.weekday().num_days_from_monday().into()))?;
                if self == LastWeek {
                    (monday.checked_sub_days(Days::new(7))?, monday)
                } else {
                    (monday, monday.checked_add_days(Days::new(7))?)
                }
            }
            _ => {
                let months = match self {
                    ThisYear | LastYear => 12,
                    ThisQuarter | LastQuarter => 3,
                    _ => 1,
                };
                let month = day.month0() / months * months + 1;
                let start = NaiveDate::from_ymd_opt(day.year(), month, 1)?;
                let width = Months::new(months);
                if matches!(self, LastYear | LastQuarter | LastMonth) {
                    (start.checked_sub_months(width)?, start)
                } else {
                    (start, start.checked_add_months(width)?)
                }
            }
        };
        let zone = now.timezone();
        let midnight = |date: NaiveDate| {
            let time = date.and_hms_opt(0, 0, 0)?;
            zone.from_local_datetime(&time)
                .earliest()
                .or_else(|| GapInfo::new(&time, &zone)?.end)
        };
        Some((midnight(bounds.0)?, midnight(bounds.1)?))
    }
}
