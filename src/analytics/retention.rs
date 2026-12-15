use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::{Interval, Metric, Scopes, aggregation_name, window, window_histogram};
use crate::search::aggregation::date_string;

/// Distinct entities per cohort and activity period within a half-open window.
pub struct Retention<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: DateTime<FixedOffset>,
    pub to: DateTime<FixedOffset>,
    pub cohort_field: &'a str,
    pub id_field: &'a str,
    pub interval: Interval<'a>,
    pub cohort_time_zone: Option<&'a str>,
    pub time_zone: Option<&'a str>,
}

impl Retention<'_> {
    pub fn aggregation(&self, scopes: &Scopes) -> Result<Value, String> {
        let cohort = scopes.scope(self.cohort_field);
        if cohort.is_some() && cohort != scopes.scope(self.date_field) && cohort == scopes.scope(self.id_field) {
            return Err(format!(
                "Retention id field [{}] is in the nested items of its cohort [{}]. The timeline between them leaves those items, and Elasticsearch cannot return to them.",
                self.id_field, self.cohort_field
            ));
        }
        let unique = Metric::Unique(self.id_field).aggregation();
        let users = scopes.enter(self.date_field, self.id_field, json!({"users": unique}));
        let histogram = window_histogram(self.date_field, self.from, self.to, self.interval, self.time_zone, 0);
        let mut sub = json!({});
        scopes.insert(&mut sub, self.cohort_field, self.id_field, "size", unique);
        scopes.insert(
            &mut sub,
            self.cohort_field,
            self.date_field,
            "periods",
            json!({
                "date_histogram": histogram, "aggs": users
            }),
        );
        let (kind, interval, _) = self.interval.parts();
        let mut histogram = json!({kind: interval, "field": self.cohort_field, "min_doc_count": 1});
        if let Some(zone) = self.cohort_time_zone {
            histogram["time_zone"] = json!(zone);
        }
        let cohorts = scopes.enter(
            self.date_field,
            self.cohort_field,
            json!({
                "cohorts": {"date_histogram": histogram, "aggs": sub}
            }),
        );
        Ok(window(
            self.name,
            self.date_field,
            &date_string(self.from),
            &date_string(self.to),
            cohorts,
        ))
    }

    pub fn extract(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let root = scopes.read(
            self.date_field,
            self.cohort_field,
            &aggregations[aggregation_name(self.name)],
        );
        let mixed_zones = self.cohort_time_zone != self.time_zone;
        let mut cohorts = Vec::new();
        for cohort in root["cohorts"]["buckets"].as_array().into_iter().flatten() {
            let size = scopes.read(self.cohort_field, self.id_field, cohort)["size"]["value"]
                .as_u64()
                .unwrap_or(0);
            let activity = scopes.read(self.cohort_field, self.date_field, cohort);
            let cohort_wall = mixed_zones
                .then(|| bucket_wall_clock(cohort, self.cohort_time_zone))
                .flatten();
            let mut periods = Vec::new();
            for period in activity["periods"]["buckets"].as_array().into_iter().flatten() {
                let before_cohort = if mixed_zones {
                    match (bucket_wall_clock(period, self.time_zone), cohort_wall) {
                        (Some(p), Some(c)) => p < c,
                        _ => period["key"].as_i64() < cohort["key"].as_i64(),
                    }
                } else {
                    period["key"].as_i64() < cohort["key"].as_i64()
                };
                if before_cohort {
                    continue;
                }
                let users = scopes.read(self.date_field, self.id_field, period);
                periods.push(
                    json!({"label": period["key_as_string"], "value": users["users"]["value"].as_u64().unwrap_or(0)}),
                );
            }
            cohorts.push(json!({"cohort": cohort["key_as_string"], "size": size, "periods": periods}));
        }
        json!({"type": "retention", "cohort_field": self.cohort_field, "interval": self.interval.parts().2, "cohorts": cohorts})
    }
}

fn bucket_wall_clock(bucket: &Value, zone: Option<&str>) -> Option<NaiveDateTime> {
    if let Some(text) = bucket["key_as_string"].as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
            return Some(dt.naive_local());
        }
        if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            return date.and_hms_opt(0, 0, 0);
        }
    }
    let millis = bucket["key"].as_i64()?;
    let utc = DateTime::from_timestamp_millis(millis)?;
    if let Some(zone) = zone {
        if let Ok(tz) = zone.parse::<Tz>() {
            return Some(utc.with_timezone(&tz).naive_local());
        }
        if let Ok(offset) = zone.parse::<FixedOffset>() {
            return Some(offset.from_utc_datetime(&utc.naive_utc()).naive_local());
        }
    }
    Some(utc.naive_utc())
}
