use chrono::{DateTime, FixedOffset};
use serde_json::{Value, json};

use super::{Interval, Metric, Scopes, aggregation_name, window, window_histogram};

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
            &self.from.to_rfc3339(),
            &self.to.to_rfc3339(),
            cohorts,
        ))
    }

    pub fn extract(&self, scopes: &Scopes, aggregations: &Value) -> Value {
        let root = scopes.read(
            self.date_field,
            self.cohort_field,
            &aggregations[aggregation_name(self.name)],
        );
        let mut cohorts = Vec::new();
        for cohort in root["cohorts"]["buckets"].as_array().into_iter().flatten() {
            let size = scopes.read(self.cohort_field, self.id_field, cohort)["size"]["value"]
                .as_u64()
                .unwrap_or(0);
            let activity = scopes.read(self.cohort_field, self.date_field, cohort);
            let mut periods = Vec::new();
            for period in activity["periods"]["buckets"].as_array().into_iter().flatten() {
                if period["key"].as_i64() < cohort["key"].as_i64() {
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
