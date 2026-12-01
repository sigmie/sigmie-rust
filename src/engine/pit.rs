use std::ops::ControlFlow;

use reqwest::Method;
use serde_json::{Value, json};

use super::response::{Error, Hit, SearchResponse, object, partial_search};
use super::transport::{Body, Client, Engine, target};

/// An open point in time. Finish by awaiting `close` or use `Client::scan`.
pub struct PointInTime {
    client: Client,
    id: String,
    keep_alive: Option<String>,
}

impl Client {
    pub async fn open_point_in_time(
        &self,
        index: &str,
        keep_alive: &str,
    ) -> Result<PointInTime, Error> {
        if keep_alive.is_empty() {
            return Err(Error::InvalidInput("expected a point-in-time keep-alive"));
        }

        let mut query = vec![("keep_alive", keep_alive)];
        let (endpoint, key) = match self.engine() {
            Engine::Elasticsearch => ("_pit", "id"),
            Engine::OpenSearch => {
                query.push(("allow_partial_pit_creation", "false"));
                ("_search/point_in_time", "pit_id")
            }
        };
        let index = if index.is_empty() { "*" } else { index };
        let path = target(index, endpoint)?;
        let response = self.send(Method::POST, &path, &query, Body::Empty).await?;
        let id = response.json[key].as_str().filter(|id| !id.is_empty());
        let Some(id) = id else {
            if partial_search(&response.json) {
                return Err(response.into_error());
            }
            return Err(Error::InvalidResponse("point-in-time response has no ID"));
        };
        let pit = PointInTime {
            client: self.clone(),
            id: id.to_owned(),
            keep_alive: Some(keep_alive.to_owned()),
        };
        if partial_search(&response.json) {
            let _ = pit.close().await;
            return Err(response.into_error());
        }
        Ok(pit)
    }

    /// Page through a query and close a snapshot opened by this call, including after a break
    /// or request error. When the body supplies a snapshot, its caller retains ownership.
    pub async fn scan(
        &self,
        index: &str,
        body: &Value,
        keep_alive: &str,
        mut on_hit: impl FnMut(Hit) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        let mut scan = self.start_scan(index, body, keep_alive).await?;
        while let Some(hit) = scan.next_hit().await? {
            if on_hit(hit).is_break() { break; }
        }
        scan.close().await
    }

    /// Begin a paged scan. Close the returned cursor to stop early and release its snapshot.
    pub async fn start_scan(&self, index: &str, body: &Value, keep_alive: &str) -> Result<Scan, Error> {
        let mut body = object(body)?.clone();
        let size = match body.get("size") {
            Some(size) => size
                .as_u64()
                .filter(|size| *size > 0)
                .ok_or(Error::InvalidInput(
                    "scan page size must be a positive integer",
                ))?,
            None => 500,
        };
        body.insert("size".into(), json!(size));
        for key in [
            "from",
            "search_after",
            "terminate_after",
            "highlight",
            "aggs",
            "aggregations",
            "suggest",
            "track_total_hits",
        ] {
            body.remove(key);
        }
        let mut sort = match body.remove("sort") {
            Some(Value::Array(sort)) => sort,
            Some(sort @ (Value::Object(_) | Value::String(_))) => vec![sort],
            Some(_) => return Err(Error::InvalidInput("invalid scan sort")),
            None => Vec::new(),
        };

        let cursor = if let Some(collapse) = body.get_mut("collapse") {
            let field = collapse["field"]
                .as_str()
                .filter(|field| !field.is_empty())
                .ok_or(Error::InvalidInput("expected a collapse field"))?
                .to_owned();
            if let Some(groups) = collapse.get_mut("inner_hits") {
                if let Some(groups) = groups.as_array_mut() {
                    for group in groups {
                        strip_highlights(group);
                    }
                } else {
                    strip_highlights(groups);
                }
            }
            let fields = body.entry("docvalue_fields").or_insert_with(|| json!([]));
            let fields = fields
                .as_array_mut()
                .ok_or(Error::InvalidInput("expected a list of doc value fields"))?;
            if !fields
                .iter()
                .any(|entry| entry == &field || entry["field"] == field)
            {
                fields.push(json!(field));
            }
            Cursor::Collapse(CollapseCursor::new(
                field,
                &sort,
                body.get("post_filter").cloned(),
            ))
        } else {
            plan_sort(self.engine(), &mut sort);
            Cursor::SearchAfter
        };
        if !sort.is_empty() {
            body.insert("sort".into(), json!(sort));
        }

        let base = body.remove("pit").filter(|pit| !pit.is_null());
        let body = Value::Object(body);
        if let Some(base) = base {
            let id = base["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or(Error::InvalidInput(
                    "a supplied point in time requires an ID",
                ))?;
            let pit = PointInTime {
                client: self.clone(),
                id: id.to_owned(),
                keep_alive: base["keep_alive"].as_str().map(str::to_owned),
            };
            return Ok(Scan::new(pit, false, body, size, cursor));
        }

        let pit = self.open_point_in_time(index, keep_alive).await?;
        Ok(Scan::new(pit, true, body, size, cursor))
    }
}

impl PointInTime {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Search the current snapshot and retain the latest snapshot ID for search and close.
    pub async fn search(&mut self, body: &Value) -> Result<SearchResponse, Error> {
        let mut body = object(body)?.clone();
        let mut pit = json!({ "id": self.id });
        if let Some(keep_alive) = &self.keep_alive {
            pit["keep_alive"] = json!(keep_alive);
        }
        body.insert("pit".into(), pit);
        let response = self
            .client
            .exchange(
                Method::POST,
                "/_search",
                &[],
                Body::Json(&Value::Object(body)),
            )
            .await?;
        let latest = response.json["pit_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or_else(|| {
                response.json["pit"]["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
            });
        if let Some(latest) = latest {
            self.id = latest.to_owned();
        }
        response.into_search()
    }

    pub async fn close(self) -> Result<(), Error> {
        let (path, body) = match self.client.engine() {
            Engine::Elasticsearch => ("/_pit", json!({ "id": self.id })),
            Engine::OpenSearch => ("/_search/point_in_time", json!({ "pit_id": [self.id] })),
        };
        let response = self
            .client
            .send(Method::DELETE, path, &[], Body::Json(&body))
            .await?;
        let closed = match self.client.engine() {
            Engine::Elasticsearch => response.json["succeeded"].as_bool() == Some(true),
            Engine::OpenSearch => response.json["pits"].as_array().is_some_and(|pits| {
                pits.iter()
                    .any(|pit| pit["pit_id"] == self.id && pit["successful"] == true)
            }),
        };
        if !closed {
            return Err(response.into_error());
        }
        Ok(())
    }

}

/// A point-in-time cursor that releases its own snapshot at exhaustion.
pub struct Scan {
    pit: Option<PointInTime>,
    owns_snapshot: bool,
    body: Value,
    size: u64,
    cursor: Cursor,
    hits: std::vec::IntoIter<Hit>,
    more: bool,
    repeated_cursor: bool,
}

impl Scan {
    fn new(pit: PointInTime, owns_snapshot: bool, body: Value, size: u64, cursor: Cursor) -> Self {
        Self { pit: Some(pit), owns_snapshot, body, size, cursor, hits: Vec::new().into_iter(),
            more: true, repeated_cursor: false }
    }

    /// Stop the scan, discarding buffered hits. A supplied snapshot remains open.
    pub async fn close(&mut self) -> Result<(), Error> {
        self.hits = Vec::new().into_iter();
        if let Some(pit) = self.pit.take() && self.owns_snapshot { pit.close().await?; }
        Ok(())
    }

    /// Retrieve the next hit, fetching another page when needed.
    pub async fn next_hit(&mut self) -> Result<Option<Hit>, Error> {
        if let Some(hit) = self.hits.next() { return Ok(Some(hit)); }
        let Some(pit) = &mut self.pit else { return Ok(None); };
        if self.repeated_cursor {
            let _ = self.close().await;
            return Err(Error::InvalidResponse("point-in-time cursor did not advance"));
        }
        if !self.more {
            self.close().await?;
            return Ok(None);
        }
        let hits = match pit.search(&self.body).await.and_then(|response| response.hits()) {
            Ok(hits) => hits,
            Err(error) => { let _ = self.close().await; return Err(error); }
        };
        let next = if hits.len() as u64 >= self.size { self.cursor.advance(&hits) } else { None };
        self.more = next.is_some();
        if let Some((key, value)) = next {
            self.repeated_cursor = self.body[key] == value;
            self.body[key] = value;
        }
        self.hits = hits.into_iter();
        let hit = self.hits.next();
        if hit.is_none() { self.close().await?; }
        Ok(hit)
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        if self.owns_snapshot && let Some(pit) = self.pit.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { let _ = pit.close().await; });
        }
    }
}

enum Cursor {
    SearchAfter,
    Collapse(CollapseCursor),
}

impl Cursor {
    fn advance(&mut self, hits: &[Hit]) -> Option<(&'static str, Value)> {
        match self {
            Self::SearchAfter => {
                let sort = &hits.last()?.sort;
                (!sort.is_empty()).then(|| ("search_after", json!(sort)))
            }
            Self::Collapse(cursor) => cursor.advance(hits).map(|filter| ("post_filter", filter)),
        }
    }
}

struct CollapseCursor {
    field: String,
    original_filter: Option<Value>,
    seen_missing: bool,
    position: CollapsePosition,
}

enum CollapsePosition {
    Seek {
        descending: bool,
        missing_first: bool,
        custom_missing: bool,
        last_present: Value,
    },
    /// Other sorts require excluding seen groups. The exclusion eventually reaches
    /// index.max_terms_count, so use a sort on the collapse field for large scans.
    Exclude(Vec<Value>),
}

impl CollapseCursor {
    fn new(field: String, sort: &[Value], original_filter: Option<Value>) -> Self {
        let position = match sort {
            [clause] if orders_by(clause, &field) && clause[&field]["numeric_type"].is_null() => {
                let options = &clause[&field];
                let missing = &options["missing"];
                CollapsePosition::Seek {
                    descending: options.as_str().or_else(|| options["order"].as_str())
                        == Some("desc"),
                    missing_first: missing == "_first",
                    custom_missing: !missing.is_null() && missing != "_first" && missing != "_last",
                    last_present: Value::Null,
                }
            }
            _ => CollapsePosition::Exclude(Vec::new()),
        };
        Self {
            field,
            original_filter: original_filter.filter(|query| !query.is_null()),
            seen_missing: false,
            position,
        }
    }

    fn advance(&mut self, hits: &[Hit]) -> Option<Value> {
        let exists = json!({ "exists": { "field": self.field } });
        let missing = json!({ "bool": { "must_not": [&exists] } });
        let group = |hit: &Hit| hit.fields[&self.field][0].clone();
        let mut filters = self.original_filter.clone().into_iter().collect::<Vec<_>>();

        match &mut self.position {
            CollapsePosition::Seek {
                descending,
                missing_first,
                custom_missing,
                last_present,
            } => {
                let last = hits.last()?;
                let after = last.sort.first()?;
                let missing_can_tie = *custom_missing || after.is_i64();
                let last_missing = group(last).is_null();
                if last_missing && !*missing_first && !missing_can_tie {
                    return None;
                }
                for hit in hits {
                    if group(hit).is_null() {
                        self.seen_missing = true;
                    } else {
                        *last_present = hit.sort.first().cloned().unwrap_or(Value::Null);
                    }
                }
                let seek = if after.is_null() || (last_missing && !missing_can_tie) {
                    if *missing_first {
                        exists
                    } else {
                        json!({ "match_none": {} })
                    }
                } else {
                    let include_tie = last_missing && missing_can_tie && last_present != after;
                    let boundary = if *descending { i64::MIN } else { i64::MAX };
                    let compare = match (*descending, include_tie) {
                        (true, true) => "lte",
                        (true, false) => "lt",
                        (false, true) => "gte",
                        (false, false) => "gt",
                    };
                    let range = if after == boundary {
                        if include_tie {
                            json!({ "term": { (&self.field): after } })
                        } else {
                            json!({ "match_none": {} })
                        }
                    } else {
                        json!({ "range": { (&self.field): { (compare): after } } })
                    };
                    if self.seen_missing {
                        json!({ "bool": { "filter": [range, exists] } })
                    } else if !*missing_first || after.is_i64() {
                        json!({ "bool": { "should": [range, missing] } })
                    } else {
                        range
                    }
                };
                filters.push(seek);
                Some(json!({ "bool": { "filter": filters } }))
            }
            CollapsePosition::Exclude(groups) => {
                for hit in hits {
                    let value = group(hit);
                    if value.is_null() {
                        self.seen_missing = true;
                    } else {
                        groups.push(value);
                    }
                }
                let mut excluded = Vec::new();
                if !groups.is_empty() {
                    excluded.push(json!({ "terms": { (&self.field): groups } }));
                }
                if self.seen_missing {
                    excluded.push(missing);
                }
                Some(json!({ "bool": { "filter": filters, "must_not": excluded } }))
            }
        }
    }
}

fn strip_highlights(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.remove("highlight");
    }
}

fn plan_sort(engine: Engine, sort: &mut Vec<Value>) {
    match engine {
        Engine::Elasticsearch => {
            if !sort
                .last()
                .is_some_and(|clause| clause.as_str() == Some("_shard_doc")
                    || clause.as_object().and_then(|object| object.keys().last())
                        .is_some_and(|field| field == "_shard_doc"))
            {
                sort.push(json!({ "_shard_doc": "asc" }));
            }
        }
        Engine::OpenSearch => {
            for field in ["_id", "_index"] {
                if !sort.iter().any(|clause| orders_by(clause, field)) {
                    sort.push(json!({ (field): "asc" }));
                }
            }
        }
    }
}

fn orders_by(clause: &Value, field: &str) -> bool {
    clause.as_str() == Some(field) || clause.get(field).is_some()
}
