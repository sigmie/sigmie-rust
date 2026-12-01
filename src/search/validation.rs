use super::{Field, Properties};
use crate::engine::Engine;
use serde_json::Value;
use std::net::IpAddr;

impl Properties {
    pub fn validate_document(&self, doc: &Value) -> Result<(), String> {
        self.validate_document_for(doc,Engine::Elasticsearch)
    }
    pub fn validate_document_for(&self, doc:&Value, engine:Engine)->Result<(),String>{
        if !doc.is_object() {
            return Err("Expected a document object.".into());
        }
        for field in &self.0 {
            if let Some(value) = doc.get(&field.name) {
                field.validate_for(value,engine)?;
            }
        }
        Ok(())
    }
}
impl Field {
    pub fn validate(&self, v: &Value) -> Result<(), String> {
        self.validate_for(v, Engine::Elasticsearch)
    }
    pub fn validate_for(&self, v: &Value, engine: Engine) -> Result<(), String> {
        if v.is_null() {
            return Ok(());
        }
        if let Some(values) = v.as_array()
            && !matches!(
                self.ty(),
                "flat_object"
                    | "flattened"
                    | "geo_point"
                    | "dense_vector"
                    | "knn_vector"
                    | "completion"
            )
        {
            for item in values {
                self.validate_for(item, engine)?;
            }
            return Ok(());
        }
        let scalar = v.is_number() || v.is_boolean() || v.is_string();
        let ignore = self.mapping["ignore_malformed"] == true && scalar;
        let ok = match self.ty() {
            "object" | "nested" => {
                self.mapping["enabled"] == false
                    || v.as_object().is_some_and(|o| {
                        (self.mapping["dynamic"] != "strict"
                            || o.keys().all(|k| self.children.resolve(k).is_some()))
                            && self.children.validate_document_for(v,engine).is_ok()
                    })
            }
            "boolean" => v.is_boolean() || ignore,
            "keyword" if self.kind() == "identifier" => v.is_i64() || v.is_u64(),
            "text" if self.kind() == "searchable_number" => {
                v.is_number() || v.as_str().is_some_and(|s| self.keyword_length(s))
            }
            "text" | "keyword" | "search_as_you_type" | "match_only_text" => {
                v.as_str().is_some_and(|s| self.keyword_length(s))
            }
            "byte" | "short" | "integer" | "long" | "float" | "half_float" | "double"
            | "scaled_float" | "unsigned_long" | "token_count" => ignore || numeric(self, v),
            "date" | "date_nanos" => ignore || document_date(self, v),
            "ip" => ignore || v.as_str().is_some_and(|s| s.parse::<IpAddr>().is_ok()),
            "completion" => {
                let entries = v
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(v));
                entries.iter().all(|v| completion(self, v))
            }
            "flat_object" | "flattened" => {
                (v.is_object() || v.is_array())
                    && (engine == Engine::OpenSearch || flattened(self, v, None, 1))
            }
            "geo_shape" => self.mapping["ignore_malformed"] == true || geometry(self, v),
            "geo_point" => geo(self, v),
            "dense_vector" | "knn_vector" => vector(self, v),
            ty if ty.ends_with("_range") => range(self, v),
            _ => true,
        };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "Invalid {} value for field {}.",
                self.ty(),
                self.name
            ))
        }
    }
    fn keyword_length(&self, s: &str) -> bool {
        if s.len() <= 8191 {
            return true;
        }
        std::iter::once(&self.mapping)
            .chain(
                self.mapping["fields"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values()),
            )
            .all(|f| {
                if f["type"] != "keyword"
                    || f["index"] == false && f["doc_values"] == false
                    || f["ignore_above"]
                        .as_u64()
                        .is_some_and(|n| s.encode_utf16().count() as u64 > n)
                {
                    return true;
                }
                match f["normalizer"].as_str() {
                    None => s.len() <= 32766,
                    Some(n) if n == "lowercase" || n.ends_with("_field_normalizer") => {
                        s.to_lowercase().len() <= 32766
                    }
                    _ => true,
                }
            })
    }
}
fn numeric(f: &Field, v: &Value) -> bool {
    if f.mapping["coerce"] == false
        && (!v.is_number()
            || matches!(f.ty(), "integer" | "long") && v.as_f64().is_some_and(|x| x.fract() != 0.))
    {
        return false;
    }
    super::filter::valid(
        f,
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
            .as_str(),
        false,
    )
}
fn document_date(f: &Field, v: &Value) -> bool {
    let format = f.mapping["format"].as_str();
    if let Some(s) = v.as_str() {
        if s.starts_with("now") || s.contains("||") {
            return false;
        }
        if f.kind() == "date_time"
            && format == Some("strict_date_optional_time_nanos")
            && !s.contains('T')
        {
            return false;
        }
        if f.mapping["meta"]["type"] == "date"
            && format == Some("strict_date_optional_time_nanos")
            && (s.contains('T') || s.len() < 10)
        {
            return false;
        }
        return super::date::date_operand(s, format);
    }
    v.as_i64().is_some()
        && format
            .unwrap_or("epoch_millis")
            .split("||")
            .any(|f| matches!(f, "epoch_millis" | "epoch_second"))
}
fn completion(f: &Field, v: &Value) -> bool {
    let contexts = f.mapping["contexts"].as_array();
    let required =
        contexts.is_some_and(|a| !a.is_empty() && a.iter().all(|c| c.get("path").is_none()));
    let valid_text = |v: &Value| {
        v.as_str()
            .is_some_and(|s| !s.contains(['\0', '\u{1e}', '\u{1f}']))
    };
    let Some(o) = v.as_object() else {
        return valid_text(v) && !required;
    };
    if o.keys()
        .any(|k| !matches!(k.as_str(), "input" | "weight" | "contexts"))
    {
        return false;
    }
    if let Some(weight) = o.get("weight")
        && !weight
            .as_i64()
            .or_else(|| weight.as_str()?.parse().ok())
            .is_some_and(|n| (0..=i32::MAX as i64).contains(&n))
    {
        return false;
    }
    if let Some(c) = o.get("contexts") {
        let Some(c) = c.as_object() else {
            return false;
        };
        let Some(def) = contexts else {
            return false;
        };
        if required && c.is_empty()
            || c.keys()
                .any(|k| !def.iter().any(|d| d["name"] == k.as_str()))
        {
            return false;
        }
    } else if required {
        return false;
    }
    o.get("input").is_none_or(|i| {
        i.as_array()
            .map_or_else(|| valid_text(i), |a| a.iter().all(valid_text))
    })
}
fn geo(f: &Field, v: &Value) -> bool {
    let altitude = f.mapping["ignore_z_value"] != false;
    let number = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    let tuple = |coords: &[Value], lat_first: bool| {
        if !(coords.len() == 2 || coords.len() == 3 && altitude && number(&coords[2]).is_some()) {
            return false;
        }
        number(&coords[usize::from(!lat_first)]).is_some_and(|n| n.abs() <= 90.)
            && number(&coords[usize::from(lat_first)]).is_some_and(|n| n.abs() <= 180.)
    };
    if let Some(a) = v.as_array() {
        if a.first().is_some_and(Value::is_number) {
            if f.mapping["ignore_malformed"] == true {
                return a.get(1).and_then(number).is_some()
                    && a.get(2).is_none_or(Value::is_number);
            }
            return a.get(2).is_none_or(Value::is_number) && tuple(a, false);
        }
        return a.iter().all(|p| p.is_null() || geo(f, p));
    }
    if f.mapping["ignore_malformed"] == true {
        return true;
    }
    if let Some(s) = v.as_str() {
        if s.contains(',') {
            return tuple(
                &s.split(',')
                    .map(|s| Value::from(s.trim()))
                    .collect::<Vec<_>>(),
                true,
            );
        }
        let text = s.trim().to_ascii_uppercase();
        if text == "POINT EMPTY" {
            return true;
        }
        if let Some((kind, coords)) = text.split_once('(')
            && matches!(kind.trim(), "POINT" | "POINT Z")
            && let Some(coords) = coords.strip_suffix(')')
        {
            let values: Vec<_> = coords.split_whitespace().map(Value::from).collect();
            return (kind.trim() != "POINT Z" || values.len() == 3) && tuple(&values, false);
        }
        return !s.is_empty()
            && s.chars()
                .take(12)
                .all(|c| "0123456789bcdefghjkmnpqrstuvwxyz".contains(c));
    }
    if let Some(obj) = v.as_object() {
        if v["type"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("point"))
        {
            return obj.len() == 2 && v["coordinates"].as_array().is_some_and(|a| tuple(a, false));
        }
        if obj
            .keys()
            .any(|k| !matches!(k.as_str(), "lat" | "lon" | "z"))
        {
            return false;
        }
        let mut coords = vec![v["lon"].clone(), v["lat"].clone()];
        if let Some(z) = v.get("z") {
            coords.push(z.clone());
        }
        return tuple(&coords, false);
    }
    false
}
fn vector(f: &Field, v: &Value) -> bool {
    let dims = f.mapping["dims"]
        .as_u64()
        .or_else(|| f.mapping["dimension"].as_u64())
        .unwrap_or(0) as usize;
    let encoding = f.mapping["element_type"]
        .as_str()
        .or(f.mapping["data_type"].as_str())
        .unwrap_or("float");
    let bytes = matches!(encoding, "bit" | "byte" | "binary");
    let length = if matches!(encoding, "bit" | "binary") {
        dims / 8
    } else {
        dims
    };
    if let Some(s) = v.as_str() {
        return bytes && s.len() == length * 2 && s.bytes().all(|b| b.is_ascii_hexdigit());
    }
    let Some(a) = v.as_array() else {
        return false;
    };
    a.len() == length
        && if bytes {
            a.iter()
                .all(|v| v.as_i64().is_some_and(|n| (-128..=127).contains(&n)))
        } else {
            a.iter()
                .all(|v| v.as_f64().is_some_and(|n| (n as f32).is_finite()))
                && {
                    let norm = a
                        .iter()
                        .filter_map(Value::as_f64)
                        .map(|x| f64::from(x as f32).powi(2))
                        .sum::<f64>() as f32;
                    f.ty() == "knn_vector"
                        || f.mapping["index"] == false
                        || norm.is_finite()
                            && match f.mapping["similarity"].as_str().unwrap_or("cosine") {
                                "dot_product" => (norm - 1.).abs() <= 0.001,
                                "cosine" => norm != 0.,
                                _ => true,
                            }
                }
        }
}
fn range(f: &Field, v: &Value) -> bool {
    let ty = f.ty().trim_end_matches("_range");
    if ty == "ip"
        && let Some(s) = v.as_str()
    {
        return s.split_once('/').is_some_and(|(ip, bits)| {
            ip.parse::<IpAddr>().is_ok_and(|ip| {
                bits.parse::<u8>()
                    .is_ok_and(|b| b <= if ip.is_ipv4() { 32 } else { 128 })
            })
        });
    }
    let Some(bounds) = v.as_object() else {
        return false;
    };
    if bounds.is_empty()
        || bounds
            .keys()
            .any(|k| !matches!(k.as_str(), "gt" | "gte" | "lt" | "lte"))
    {
        return false;
    }
    let mut field = f.clone();
    field.mapping["type"] = Value::from(ty);
    let mut lower = None;
    let mut upper = None;
    for (op, v) in bounds.iter().filter(|(_, v)| !v.is_null()) {
        if ty == "date" {
            let text = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            if !super::date::date_operand(&text, field.mapping["format"].as_str())
                || text.starts_with("now")
            {
                return false;
            }
            let n = super::date::start_of_day(&text)
                .map(|d| {
                    d + if matches!(op.as_str(), "gt" | "lte") {
                        86399999
                    } else {
                        0
                    }
                })
                .or_else(|| super::date::epoch(&text, false));
            if let Some(n) = n {
                if op.starts_with('g') {
                    lower = Some((n as f64, op == "gt"));
                } else {
                    upper = Some((n as f64, op == "lt"));
                }
            }
            continue;
        }
        if ty == "ip" {
            continue;
        }
        if field.validate(v).is_err() {
            return false;
        }
        if let Some(raw) = v.as_f64().or_else(|| v.as_str()?.parse().ok()) {
            let x = match ty {
                "integer" | "long" => raw.trunc(),
                "float" => f64::from(raw as f32),
                _ => raw,
            };
            if op.starts_with('g') {
                lower = Some((x, op == "gt"));
            } else {
                upper = Some((x, op == "lt"));
            }
        }
    }
    if ty == "ip" {
        let mut lo = u128::MIN;
        let mut hi = u128::MAX;
        for (op, v) in bounds.iter().filter(|(_, v)| !v.is_null()) {
            let Some(ip) = v.as_str().and_then(packed_ip) else {
                return false;
            };
            match op.as_str() {
                "gt" => {
                    let Some(n) = ip.checked_add(1) else {
                        return false;
                    };
                    lo = n;
                }
                "gte" => lo = ip,
                "lt" => {
                    let Some(n) = ip.checked_sub(1) else {
                        return false;
                    };
                    hi = n;
                }
                _ => hi = ip,
            }
        }
        return lo <= hi;
    }
    match (lower, upper) {
        (Some((lo, a)), Some((hi, b))) => {
            if lo == hi {
                !a && !b
            } else if a && b {
                match ty {
                    "integer" | "long" | "date" => lo + 1. < hi,
                    "float" => f64::from((lo as f32).next_up()) < hi,
                    _ => lo.next_up() < hi,
                }
            } else {
                lo < hi
            }
        }
        _ => true,
    }
}

fn packed_ip(s: &str) -> Option<u128> {
    let (s, scope) = s.split_once('%').map_or((s, None), |(a, b)| (a, Some(b)));
    if scope.is_some_and(|name| name.is_empty() || s.contains('.') || !s.contains(':')) {
        return None;
    }
    Some(match s.parse().ok()? {
        IpAddr::V4(a) => u128::from(a.to_ipv6_mapped()),
        IpAddr::V6(a) => u128::from(a),
    })
}
fn flattened(f: &Field, v: &Value, path: Option<&str>, depth: u64) -> bool {
    if f.mapping["index"] == false && f.mapping["doc_values"] == false {
        return true;
    }
    if let Some(a) = v.as_array() {
        return a.iter().all(|v| flattened(f, v, path, depth));
    }
    if let Some(o) = v.as_object() {
        return depth <= f.mapping["depth_limit"].as_u64().unwrap_or(20)
            && o.iter().all(|(k, v)| {
                flattened(
                    f,
                    v,
                    Some(&path.map_or_else(|| k.clone(), |p| format!("{p}.{k}"))),
                    depth + 1,
                )
            });
    }
    let v = if v.is_null() {
        &f.mapping["null_value"]
    } else {
        v
    };
    if v.is_null() {
        return true;
    }
    let text = v
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string());
    path.is_some_and(|p| {
        !p.contains('\0')
            && (p.len() + 1 + text.len() <= 32766
                || f.mapping["ignore_above"]
                    .as_u64()
                    .is_some_and(|n| text.encode_utf16().count() as u64 > n))
    })
}
fn geometry(f: &Field, v: &Value) -> bool {
    let max = if f.mapping["ignore_z_value"] == false {
        2
    } else {
        3
    };
    fn coords(v: &Value, depth: usize, max: usize) -> bool {
        v.as_array().is_some_and(|a| {
            if depth == 0 {
                (2..=max).contains(&a.len()) && a.iter().all(Value::is_number)
            } else {
                !a.is_empty() && a.iter().all(|c| coords(c, depth - 1, max))
            }
        })
    }
    if let Some(s) = v.as_str() {
        let text = s.trim().to_ascii_uppercase();
        let i = text
            .find(|c: char| c.is_whitespace() || c == '(')
            .unwrap_or(text.len());
        let (kind, rest) = text.split_at(i);
        let rest = rest.trim();
        if !matches!(
            kind,
            "POINT"
                | "MULTIPOINT"
                | "LINESTRING"
                | "MULTILINESTRING"
                | "POLYGON"
                | "MULTIPOLYGON"
                | "BBOX"
                | "GEOMETRYCOLLECTION"
        ) {
            return false;
        }
        if rest == "EMPTY" {
            return true;
        }
        let z = rest.strip_prefix('Z');
        let Some(body) = z
            .unwrap_or(rest)
            .trim()
            .strip_prefix('(')
            .and_then(|b| b.strip_suffix(')'))
        else {
            return false;
        };
        if kind != "POINT" {
            return true;
        }
        let values: Vec<_> = body.split_whitespace().collect();
        return (2..=max).contains(&values.len())
            && (z.is_none() || values.len() == 3)
            && values
                .iter()
                .all(|v| v.parse::<f64>().is_ok_and(f64::is_finite));
    }
    let Some(kind) = v["type"].as_str() else {
        return false;
    };
    let c = &v["coordinates"];
    match kind.to_ascii_lowercase().as_str() {
        "point" => coords(c, 0, max),
        "multipoint" => coords(c, 1, max),
        "envelope" => c.as_array().is_some_and(|v| v.len() == 2) && coords(c, 1, max),
        "linestring" => c.as_array().is_some_and(|v| v.len() >= 2) && coords(c, 1, max),
        "multilinestring" | "polygon" => coords(c, 2, max),
        "multipolygon" => coords(c, 3, max),
        "geometrycollection" => v["geometries"]
            .as_array()
            .is_some_and(|g| !g.is_empty() && g.iter().all(|v| geometry(f, v))),
        _ => false,
    }
}
