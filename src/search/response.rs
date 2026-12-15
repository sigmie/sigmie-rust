use std::sync::OnceLock;

use super::{Field, InnerHits, Properties};
use crate::engine::{Error, Hit, SearchResponse, SearchTotal};
use crate::semantic::SemanticQuery;
use serde_json::{Map, Value, json};

/// One keyword query and its optional field scope.
#[derive(Clone, Debug, PartialEq)]
pub struct KeywordQuery {
    pub text: String,
    pub weight: f64,
    pub fields: Option<Vec<String>>,
}

/// The inputs and formatting settings used to produce one search response.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchContext {
    pub queries: Vec<KeywordQuery>,
    pub semantic_queries: Vec<SemanticQuery>,
    pub fields: Option<Vec<String>>,
    pub filters: String,
    pub sort: String,
    pub facets: String,
    pub facet_filter: String,
    pub facet_fields: Vec<String>,
    pub size: usize,
    pub from: usize,
    pub search_after: Option<Vec<Value>>,
    pub autocomplete_prefix: Option<String>,
    pub inner_hits: InnerHits,
    pub except: Vec<String>,
    pub collapse: Option<Value>,
    pub highlight: Option<Value>,
}

/// Results of a keyword or semantic search, with the original engine response available.
#[derive(Debug)]
pub struct SearchResult {
    hits: Vec<Hit>,
    diagnostics: Vec<SearchDiagnostic>,
    output: SearchOutput,
    php: OnceLock<Value>,
}

/// A recoverable filter, facet or sort problem reported while building a search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDiagnostic {
    pub message: String,
    pub field: Option<String>,
}

impl SearchDiagnostic {
    pub(super) fn from_raw(error: &Value) -> Self {
        Self {
            message: error["message"].as_str().unwrap_or("Invalid expression").into(),
            field: error["field"].as_str().map(str::to_owned),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchPagination {
    /// One-based page for offset pagination. A cursor has no page number.
    pub page: Option<usize>,
    pub per_page: usize,
    /// Exact page count when available. Collapse, early termination and lower-bound totals
    /// leave it unknown.
    pub total_pages: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct SearchOutput {
    pub(super) raw: SearchResponse,
    pub(super) raw_facets: Option<SearchResponse>,
    pub(super) formatted: FormattedSearch,
    pub(super) context: SearchContext,
}

#[derive(Debug)]
pub(super) struct FormattedSearch {
    pub(super) native: Value,
    pub(super) pagination: SearchPagination,
}

impl FormattedSearch {
    pub(super) fn into_php(mut self) -> Value {
        crate::php_json::stringify_bigints(&mut self.native);
        self.native
    }
}

impl SearchOutput {
    pub(crate) fn typed(self) -> Result<SearchResult, Error> {
        let hits = self.formatted.native["hits"]
            .as_array()
            .expect("formatted search has a hit list")
            .iter()
            .map(Hit::from_raw)
            .collect::<Result<_, _>>()?;
        let diagnostics = self.formatted.native["errors"]
            .as_array()
            .expect("formatted search has diagnostics")
            .iter()
            .map(SearchDiagnostic::from_raw)
            .collect();
        Ok(SearchResult {
            hits,
            diagnostics,
            output: self,
            php: OnceLock::new(),
        })
    }
}

impl SearchResult {
    /// Formatted hits with the search's source and highlight settings applied.
    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    /// The engine's total, including its relation when reported.
    pub fn total(&self) -> Option<SearchTotal> {
        self.output.raw.total()
    }

    pub fn pagination(&self) -> SearchPagination {
        self.output.formatted.pagination
    }

    pub fn diagnostics(&self) -> &[SearchDiagnostic] {
        &self.diagnostics
    }

    pub fn context(&self) -> &SearchContext {
        &self.output.context
    }

    pub fn raw(&self) -> &SearchResponse {
        &self.output.raw
    }

    /// Facet counts and statistics keyed by the requested field.
    pub fn facets(&self) -> &Map<String, Value> {
        self.output.formatted.native["facets"]
            .as_object()
            .expect("formatted search has a facet map")
    }

    /// The separate engine response for semantic facet counts, when the search needed one.
    pub fn raw_facets(&self) -> Option<&SearchResponse> {
        self.output.raw_facets.as_ref()
    }

    /// The PHP search response, including formatted facets and full diagnostic details.
    pub fn php(&self) -> &Value {
        self.php.get_or_init(|| {
            let mut value = self.output.formatted.native.clone();
            crate::php_json::stringify_bigints(&mut value);
            value
        })
    }
}

pub(crate) fn check(v: &Value) -> Result<(), String> {
    let shards = &v["_shards"];
    let clusters = &v["_clusters"];
    if !v["error"].is_null() {
        return Err(v["error"].to_string());
    }
    if let Some(status) = v["status"].as_u64().filter(|status| *status >= 400) {
        return Err(format!("Search returned HTTP {status}."));
    }
    if v["timed_out"] == true
        || shards["failed"].as_u64().unwrap_or(0) > 0
        || shards["successful"]
            .as_u64()
            .zip(shards["total"].as_u64())
            .is_some_and(|(s, t)| s < t)
        || ["partial", "failed"]
            .iter()
            .any(|k| clusters[k].as_u64().unwrap_or(0) > 0)
    {
        return Err("Search returned incomplete results.".into());
    }
    Ok(())
}
/// Preserve object-shaped hit metadata when reading JSON exported from PHP arrays.
fn normalize_hit_maps(hit: &mut Value) {
    for key in ["_source", "fields", "highlight", "inner_hits"] {
        if let Some(value) = hit.get_mut(key)
            && value.is_array()
        {
            let Value::Array(items) = value.take() else {
                unreachable!()
            };
            *value = Value::Object(
                items
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| (index.to_string(), item))
                    .collect(),
            );
        }
    }
    if let Some(groups) = hit.get_mut("inner_hits").and_then(Value::as_object_mut) {
        for group in groups.values_mut() {
            if let Some(hits) = group.pointer_mut("/hits/hits").and_then(Value::as_array_mut) {
                for hit in hits {
                    normalize_hit_maps(hit);
                }
            }
        }
    }
}

pub(super) fn summary(response: &Value) -> Value {
    let hits = &response["hits"];
    let mut rows = hits["hits"].as_array().cloned().unwrap_or_default();
    for hit in &mut rows {
        normalize_hit_maps(hit);
    }
    let total = &hits["total"];
    let mut summary = json!({
        "hits": rows, "total": total.as_u64().or_else(|| total["value"].as_u64()),
        "total_relation": total["relation"], "max_score": hits["max_score"],
        "timed_out": response["timed_out"].as_bool().unwrap_or(false),
        "processing_time_ms": response["took"].as_u64().unwrap_or(0),
    });
    for key in ["_shards", "terminated_early"] {
        if let Some(value) = response.get(key) {
            summary[key] = value.clone();
        }
    }
    summary
}

pub(super) fn hide_vectors(hit: &mut Value) {
    if let Some(source) = hit.get_mut("_source").and_then(Value::as_object_mut) {
        source.remove("_embeddings");
    }
    for group in hit
        .get_mut("inner_hits")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        if let Some(members) = group["hits"]["hits"].as_array_mut() {
            for hit in members {
                hide_vectors(hit);
            }
        }
    }
}
fn named<'a>(map: &'a Value, key: &str) -> &'a Value {
    map.get(key)
        .or_else(|| {
            let index = key.parse::<usize>().ok()?;
            (index.to_string() == key).then(|| map.get(index)).flatten()
        })
        .unwrap_or(&Value::Null)
}

pub(super) fn facets(
    properties: &Properties,
    fields: &[String],
    raw: &Value,
    aliases: &std::collections::BTreeMap<String, String>,
) -> Result<Value, String> {
    let mut out = json!({});
    for path in fields {
        let Some((field, nesting)) = properties.resolve(path) else {
            continue;
        };
        let mut aggs = named(raw, aliases.get(path).unwrap_or(path));
        if nesting.is_some() {
            while let Some(n) = aggs.get("_nested") {
                aggs = n;
            }
            aggs = named(aggs, path);
        }
        out[path] = facet(field, path, aggs, nesting.is_some())?;
    }
    Ok(out)
}
fn facet(field: &Field, path: &str, aggs: &Value, nested: bool) -> Result<Value, String> {
    let count = |b: &Value| {
        if nested {
            b["_documents"]["doc_count"].as_u64()
        } else {
            b["doc_count"].as_u64()
        }
        .unwrap_or(0)
    };
    if field.kind() == "price" {
        let histogram = &aggs[format!("{path}_histogram")];
        let buckets = histogram["buckets"].as_array().cloned().unwrap_or_default();
        let interval = histogram["meta"]["interval"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.);
        let mut out = json!({});
        let mut next: Option<f64> = None;
        for bucket in buckets {
            let lower = bucket["key"].as_f64().ok_or("Missing numeric histogram key.")?;
            if let Some(width) = interval {
                let step = (lower / width).round();
                if let Some(mut i) = next {
                    if step - i >= 100000. || out.as_object().unwrap().len() as f64 + (step - i) > 100000. {
                        return Err("Histogram exceeds 100,000 buckets. Use a larger interval.".into());
                    }
                    // Relative offsets prevent an unrepresentably large lower bound from stalling the loop.
                    for offset in 0..((step - i).max(0.) as usize) {
                        let value = (i + offset as f64) * width;
                        out[value.to_string()] = json!(0);
                    }
                    i = step + 1.;
                    next = Some(i);
                } else {
                    next = Some(step + 1.);
                }
            }
            out[lower.to_string()] = json!(count(&bucket));
            if out.as_object().unwrap().len() > 100000 {
                return Err("Histogram exceeds 100,000 buckets. Use a larger interval.".into());
            }
        }
        return Ok(
            json!({"histogram":out,"min":aggs[format!("{path}_min")]["value"],"max":aggs[format!("{path}_max")]["value"]}),
        );
    }
    if matches!(field.ty(), "date" | "date_nanos") {
        return Ok(
            json!({"count":count(&aggs[format!("{path}_present")]),"min":aggs[path]["min_as_string"],"max":aggs[path]["max_as_string"]}),
        );
    }
    if matches!(field.ty(), "text" | "keyword") {
        let mut counts = json!({});
        for bucket in named(aggs, path)["buckets"].as_array().into_iter().flatten() {
            if let Some(key) = bucket.get("key") {
                counts[key.as_str().map(str::to_owned).unwrap_or_else(|| key.to_string())] = json!(count(bucket));
            }
        }
        return Ok(counts);
    }
    Ok(aggs.get(path).cloned().unwrap_or_else(|| json!([])))
}

pub(super) fn format_highlights(
    hit: &mut Value,
    properties: &Properties,
    options: &Value,
    plain_tags: Option<&super::builder::PlainHighlightTags>,
) {
    let default_encoder = options["encoder"].as_str() == Some("default");
    if let Some(fields) = hit.get_mut("highlight").and_then(Value::as_object_mut) {
        for (name, values) in fields {
            let is_html = properties.resolve(name).is_some_and(|(f, _)| f.kind() == "h_t_m_l");
            if !is_html && !default_encoder {
                continue;
            }
            let opts = &options["fields"][name];
            let tag = |key: &str| {
                opts[key]
                    .get(0)
                    .or_else(|| options[key].get(0))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            };
            if let (Some(pre), Some(post), Some(fragments)) = (tag("pre_tags"), tag("post_tags"), values.as_array_mut())
            {
                for fragment in fragments {
                    if let Some(text) = fragment.as_str() {
                        *fragment = Value::String(if is_html {
                            highlight_html(text, pre, post)
                        } else {
                            let (out_pre, out_post) = match plain_tags {
                                Some(tags) if pre == tags.marker_pre && post == tags.marker_post => {
                                    (tags.out_pre.as_str(), tags.out_post.as_str())
                                }
                                _ => (pre, post),
                            };
                            escape_plain_highlight(text, pre, post, out_pre, out_post)
                        });
                    }
                }
            } else if !is_html
                && default_encoder
                && let Some(fragments) = values.as_array_mut()
            {
                for fragment in fragments {
                    if let Some(text) = fragment.as_str() {
                        *fragment = Value::String(escape_html(text));
                    }
                }
            }
        }
    }
    for group in hit
        .get_mut("inner_hits")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        for child in group["hits"]["hits"].as_array_mut().into_iter().flatten() {
            format_highlights(child, properties, options, plain_tags);
        }
    }
}

fn escape_plain_highlight(
    mut fragment: &str,
    marker_pre: &str,
    marker_post: &str,
    out_pre: &str,
    out_post: &str,
) -> String {
    let mut out = String::with_capacity(fragment.len());
    while let Some(open) = fragment.find(marker_pre) {
        let after = &fragment[open + marker_pre.len()..];
        let Some(end) = after.find(marker_post) else {
            break;
        };
        if let Some(inner) = after[..end].find(marker_pre) {
            let next = open + marker_pre.len() + inner;
            push_html_escaped(&mut out, &fragment[..next]);
            fragment = &fragment[next..];
            continue;
        }
        push_html_escaped(&mut out, &fragment[..open]);
        out.push_str(out_pre);
        push_html_escaped(&mut out, &after[..end]);
        out.push_str(out_post);
        fragment = &after[end + marker_post.len()..];
    }
    push_html_escaped(&mut out, fragment);
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_html_escaped(&mut out, text);
    out
}

fn push_html_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
}

fn highlight_html(mut fragment: &str, pre: &str, post: &str) -> String {
    let mut formatted = String::new();
    while let Some(open) = fragment.find(pre) {
        let after = &fragment[open + pre.len()..];
        let Some(end) = after.find(post) else {
            break;
        };
        if let Some(inner) = after[..end].find(pre) {
            let next = open + pre.len() + inner;
            formatted.push_str(&fragment[..next]);
            fragment = &fragment[next..];
            continue;
        }
        formatted.push_str(&fragment[..open]);
        let text = &after[..end];
        let run = |out: &mut String, s: &str| {
            if !s.is_empty() {
                out.push_str(pre);
                out.push_str(s);
                out.push_str(post);
            }
        };
        let mut start = 0;
        let mut cursor = 0;
        while let Some(offset) = text[cursor..].find('<') {
            let i = cursor + offset;
            if let Some(len) = html_tag_len(&text[i..]) {
                run(&mut formatted, &text[start..i]);
                start = i + len;
                formatted.push_str(&text[i..start]);
                cursor = start;
            } else {
                cursor = i + 1;
            }
        }
        if text.is_empty() {
            formatted.push_str(pre);
            formatted.push_str(post);
        } else {
            run(&mut formatted, &text[start..]);
        }
        fragment = &after[end + post.len()..];
    }
    formatted.push_str(fragment);
    formatted
}
fn html_tag_len(tag: &str) -> Option<usize> {
    if let Some(comment) = tag.strip_prefix("<!--") {
        return comment.find("-->").map(|n| n + 7);
    }
    let bytes = tag.as_bytes();
    let mut i = if bytes.get(1) == Some(&b'/') { 2 } else { 1 };
    if !bytes.get(i)?.is_ascii_alphabetic() {
        return None;
    }
    i += 1;
    let mut quoted = None;
    for (pos, &b) in bytes.iter().enumerate().skip(i) {
        if let Some(q) = quoted {
            if b == q {
                quoted = None;
            }
        } else {
            match b {
                b'\'' | b'"' => quoted = Some(b),
                b'>' => return Some(pos + 1),
                b'<' => return None,
                _ => {}
            }
        }
    }
    None
}
