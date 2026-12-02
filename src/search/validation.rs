use super::{Field, Properties};
use crate::{engine::Engine, source::document_values};
use serde_json::Value;
use std::net::IpAddr;

impl Properties {
    pub fn validate_document(&self, doc: &Value) -> Result<(), String> {
        self.validate_document_for(doc, Engine::Elasticsearch)
    }
    pub fn validate_document_for(&self, doc: &Value, engine: Engine) -> Result<(), String> {
        if !doc.is_object() {
            return Err("Expected a document object.".into());
        }
        let mut errors = Vec::new();
        self.check_fields(doc, "", engine, &mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!("Document validation failed: {}", errors.join(", ")))
        }
    }

    fn check_fields(&self, doc: &Value, parent: &str, engine: Engine, errors: &mut Vec<String>) {
        fn visit(fields: &Properties, prefix: &str, check: &mut impl FnMut(&str, &Field)) {
            for field in &fields.0 {
                if prefix.is_empty() && field.name == "_embeddings" {
                    continue;
                }
                let path = format!("{prefix}{}", field.name);
                check(&path, field);
                if !field.children.0.is_empty() && field.mapping_options()["enabled"] != false {
                    visit(&field.children, &format!("{path}."), check);
                }
            }
        }
        visit(self, "", &mut |path, field| {
            let full = format!("{parent}{path}");
            for value in document_values(doc, path, Some(self)) {
                if let Err(message) = field.check_value(&full, value, engine)
                    && !errors.contains(&message)
                {
                    errors.push(message);
                }
            }
        });
    }
}
impl Field {
    pub fn validate(&self, v: &Value) -> Result<(), String> {
        self.validate_for(v, Engine::Elasticsearch)
    }
    pub fn validate_for(&self, v: &Value, engine: Engine) -> Result<(), String> {
        if self.ty().ends_with("_range") && v.as_array().is_some_and(Vec::is_empty) {
            return Err(format!("Range field {} requires at least one bound.", self.name));
        }
        self.check_value(&self.name, v, engine)?;
        let mut errors = Vec::new();
        if self.mapping_options()["enabled"] != false {
            self.children
                .check_fields(v, &format!("{}.", self.name), engine, &mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join(", "))
        }
    }

    fn check_value(&self, path: &str, v: &Value, engine: Engine) -> Result<(), String> {
        if v.is_null() {
            return Ok(());
        }
        if matches!(self.ty(), "nested" | "object") {
            if self.mapping_options()["enabled"] == false {
                return Ok(());
            }
            let kind = if self.ty() == "nested" { "Nested" } else { "Object" };
            let records = v
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(v));
            for record in records
                .iter()
                .filter(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty))
            {
                let Some(object) = record.as_object() else {
                    let expected = if v.is_array() {
                        "an array of objects"
                    } else {
                        "an object"
                    };
                    return Err(format!("{kind} field {path} must be {expected}."));
                };
                if self.mapping_options()["dynamic"] == "strict"
                    && let Some(key) = object.keys().find(|key| {
                        !self.children.0.iter().any(|f| {
                            f.name == **key || key.strip_prefix(&f.name).is_some_and(|rest| rest.starts_with('.'))
                        })
                    })
                {
                    return Err(format!("Strict field {path} has no mapped property {key}."));
                }
            }
            return Ok(());
        }
        if let Some(values) = v.as_array()
            && !matches!(
                self.ty(),
                "flat_object" | "flattened" | "geo_point" | "dense_vector" | "knn_vector" | "completion"
            )
        {
            for item in values {
                self.check_value(path, item, engine)?;
            }
            return Ok(());
        }
        let scalar = v.is_number() || v.is_boolean() || v.is_string();
        let ignore = self.mapping_options()["ignore_malformed"] == true && scalar;
        let kind = self.kind();
        let message = match self.ty() {
            "keyword" if kind == "identifier" => {
                if v.is_i64() || v.is_u64() {
                    return Ok(());
                }
                format!("The field {path} mapped as identifier must be an integer")
            }
            "text" if kind == "searchable_number" && v.is_number() => return Ok(()),
            "text" | "keyword" | "search_as_you_type" | "match_only_text" => match v.as_str() {
                Some(text) if self.keyword_length(text) => return Ok(()),
                Some(_) => format!("The field {path} exceeds the keyword term limit of 32766 bytes"),
                None if kind == "image" => {
                    format!("The field {path} mapped as image must be a string (URL, base64, or file path)")
                }
                None => format!("The field {path} mapped as {kind} must be a string"),
            },
            "boolean" if !v.is_boolean() && !ignore => format!("The field {path} mapped as boolean must be a boolean"),
            "byte" | "short" | "integer" | "long" | "float" | "half_float" | "double" | "scaled_float"
            | "unsigned_long" | "token_count"
                if !ignore && !numeric(self, v) =>
            {
                format!("The field {path} mapped as {kind} must be a number")
            }
            "ip" if !ignore && v.as_str().and_then(packed_ip).is_none() => {
                format!("The field {path} must be an IP address")
            }
            "date" | "date_nanos" if !ignore && !document_date(self, v) => date_error(self, path, v),
            "geo_shape" if self.mapping_options()["ignore_malformed"] != true && !geometry(self, v) => {
                format!("The field {path} must contain a GeoJSON or WKT geometry")
            }
            "geo_point" if !geo(self, v) => {
                if self.mapping_options()["ignore_malformed"] == true {
                    format!("The field {path} has invalid numeric coordinates.")
                } else {
                    format!("The field {path} mapped as geo_point must have valid lat and lon coordinates.")
                }
            }
            "flat_object" | "flattened" => {
                if v.is_object() || v.is_array() {
                    if engine == Engine::OpenSearch || flattened(self, v, None, 1) {
                        return Ok(());
                    }
                }
                if self.ty() == "flattened" && kind != "flat_object" {
                    format!("The field {path} does not fit its flattened mapping")
                } else if !v.is_object() && !v.is_array() {
                    format!("The field {path} mapped as flat_object must be an object or array")
                } else {
                    format!("The field {path} exceeds flattened indexing limits or has an invalid key")
                }
            }
            "dense_vector" | "knn_vector" if !vector(self, v) => {
                let element = self.mapping_options()["element_type"]
                    .as_str()
                    .or(self.mapping_options()["data_type"].as_str())
                    .unwrap_or("float");
                format!("The field {path} must contain a valid {element} vector.")
            }
            "completion" => {
                let entries = v
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(v));
                let required = self.mapping_options()["contexts"]
                    .as_array()
                    .is_some_and(|contexts| !contexts.is_empty() && contexts.iter().all(|c| c.get("path").is_none()));
                for entry in entries {
                    if !completion(self, entry) {
                        return Err(format!("The field {path} must contain completion strings or objects"));
                    }
                    if required
                        && entry
                            .get("contexts")
                            .and_then(Value::as_object)
                            .is_none_or(|c| c.is_empty())
                    {
                        return Err(format!("The field {path} needs contexts on every suggestion"));
                    }
                }
                return Ok(());
            }
            ty if ty.ends_with("_range") => return range(self, path, v),
            _ => return Ok(()),
        };
        Err(message)
    }
    fn keyword_length(&self, s: &str) -> bool {
        if s.len() <= 8191 {
            return true;
        }
        std::iter::once(self)
            .chain(self.subfields())
            .map(Field::mapping_options)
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
                    Some(n) if n == "lowercase" || n.ends_with("_field_normalizer") => s.to_lowercase().len() <= 32766,
                    _ => true,
                }
            })
    }
}
fn numeric(f: &Field, v: &Value) -> bool {
    if f.ty() == "long" && v.as_str().is_some_and(|text| text.trim() != text) {
        return false;
    }
    if f.mapping_options()["coerce"] == false
        && (!v.is_number() || matches!(f.ty(), "integer" | "long") && v.as_f64().is_some_and(|x| x.fract() != 0.))
    {
        return false;
    }
    super::filter::valid(
        f,
        v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()).as_str(),
        false,
    )
}
fn date_error(field: &Field, path: &str, value: &Value) -> String {
    if field.mapping_options()["format"] == "strict_date_optional_time_nanos" {
        let invalid_string = value.as_str().is_none_or(|text| text.contains('\0'));
        match field.mapping_options()["meta"]["type"].as_str() {
            Some("date") if invalid_string => return format!("The field {path} mapped as date must be a date string"),
            Some("date") => {
                return format!(
                    "The field {path} mapped as date must be a string in one of the following formats: Y-m-d"
                );
            }
            Some("date_time") if invalid_string => {
                return format!("The field {path} mapped as datetime must be a datetime string");
            }
            Some("date_time") => {
                return format!(
                    r"The field {path} mapped as date_time must be a string in one of the following formats: Y-m-d\TH:i:s.uP, Y-m-d\TH:i:s.u\Z, Y-m-d\TH:i:s.uO, Y-m-d\TH:i:s.u, Y-m-d\TH:i:sP, Y-m-d\TH:i:s\Z, Y-m-d\TH:i:sO, Y-m-d\TH:i:s"
                );
            }
            _ => {}
        }
    }
    format!("The field {path} does not match its configured date formats")
}

fn document_date(f: &Field, v: &Value) -> bool {
    let format = f.mapping_options()["format"].as_str();
    if let Some(s) = v.as_str() {
        if s.starts_with("now") || s.contains("||") {
            return false;
        }
        if format == Some("strict_date_optional_time_nanos") {
            match f.mapping_options()["meta"]["type"].as_str() {
                Some("date") => return calendar_date(s) && super::date::date_operand(s, format),
                Some("date_time") => return sigmie_datetime(s),
                _ => {}
            }
        }
        return super::date::date_operand(s, format);
    }
    let Some(number) = v.as_number() else {
        return false;
    };
    let text = number.to_string();
    format.unwrap_or("epoch_millis").split("||").any(|fmt| match fmt {
        "epoch_second" => super::date::epoch(&text, true).is_some(),
        "epoch_millis" => super::date::epoch(&text, false).is_some(),
        _ => false,
    })
}
fn calendar_date(value: &str) -> bool {
    let date = value.strip_prefix('-').unwrap_or(value);
    date.len() == 10
        && !value.starts_with("-0000")
        && !value.starts_with('+')
        && date.as_bytes().get(4) == Some(&b'-')
        && date.as_bytes().get(7) == Some(&b'-')
}

fn sigmie_datetime(value: &str) -> bool {
    let Some((date, time)) = value.split_once('T') else {
        return false;
    };
    if !calendar_date(date) || !time.is_ascii() {
        return false;
    }
    let clock = time.split(['+', '-', 'Z']).next().unwrap_or("");
    if clock.split('.').next().is_none_or(|hms| hms.len() != 8) {
        return false;
    }
    let suffix = &time[clock.len()..];
    if matches!(suffix, "" | "Z") {
        return super::date::date_operand(value, None);
    }
    let offset = &suffix.as_bytes()[1..];
    if !suffix.starts_with(['+', '-']) {
        return false;
    }
    let (minutes, seconds) = match offset.len() {
        4 => (4, None),
        5 if offset[2] == b':' => (5, None),
        6 => (4, Some(&offset[4..])),
        8 if offset[2] == b':' && offset[5] == b':' => (5, Some(&offset[6..])),
        _ => return false,
    };
    if !offset[..minutes]
        .iter()
        .enumerate()
        .all(|(i, c)| c.is_ascii_digit() || (minutes == 5 && i == 2 && *c == b':'))
    {
        return false;
    }
    if let Some(seconds) = seconds
        && (!seconds.iter().all(u8::is_ascii_digit)
            || seconds[0] > b'5'
            || (offset.starts_with(b"18") && seconds != b"00"))
    {
        return false;
    }
    super::date::date_operand(&value[..value.len() - offset.len() + minutes], None)
}

fn completion(f: &Field, v: &Value) -> bool {
    let contexts = f.mapping_options()["contexts"].as_array();
    let valid_text = |v: &Value| v.as_str().is_some_and(|s| !s.contains(['\0', '\u{1e}', '\u{1f}']));
    let Some(o) = v.as_object() else {
        return valid_text(v);
    };
    if o.keys().any(|k| !matches!(k.as_str(), "input" | "weight" | "contexts")) {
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
        if def.is_empty() || c.keys().any(|k| !def.iter().any(|d| d["name"] == k.as_str())) {
            return false;
        }
    }
    o.get("input")
        .is_none_or(|i| i.as_array().map_or_else(|| valid_text(i), |a| a.iter().all(valid_text)))
}
fn geo(f: &Field, v: &Value) -> bool {
    let altitude = f.mapping_options()["ignore_z_value"] != false;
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
            if f.mapping_options()["ignore_malformed"] == true {
                return a.get(1).and_then(number).is_some() && a.get(2).is_none_or(Value::is_number);
            }
            return a.get(2).is_none_or(Value::is_number) && tuple(a, false);
        }
        return a.iter().all(|p| p.is_null() || geo(f, p));
    }
    if f.mapping_options()["ignore_malformed"] == true {
        return true;
    }
    if let Some(s) = v.as_str() {
        if s.contains(',') {
            return tuple(&s.split(',').map(|s| Value::from(s.trim())).collect::<Vec<_>>(), true);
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
        if v["type"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("point")) {
            return obj.len() == 2 && v["coordinates"].as_array().is_some_and(|a| tuple(a, false));
        }
        if obj.keys().any(|k| !matches!(k.as_str(), "lat" | "lon" | "z")) {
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
    let dims = f.mapping_options()["dims"]
        .as_u64()
        .or_else(|| f.mapping_options()["dimension"].as_u64())
        .unwrap_or(0) as usize;
    let encoding = f.mapping_options()["element_type"]
        .as_str()
        .or(f.mapping_options()["data_type"].as_str())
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
            a.iter().all(|v| v.as_i64().is_some_and(|n| (-128..=127).contains(&n)))
        } else {
            a.iter().all(|v| v.as_f64().is_some_and(|n| (n as f32).is_finite())) && {
                let norm = a
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|x| f64::from(x as f32).powi(2))
                    .sum::<f64>() as f32;
                f.ty() == "knn_vector"
                    || f.mapping_options()["index"] == false
                    || norm.is_finite()
                        && match f.mapping_options()["similarity"].as_str().unwrap_or("cosine") {
                            "dot_product" => (norm - 1.).abs() <= 0.001,
                            "cosine" => norm != 0.,
                            _ => true,
                        }
            }
        }
}
fn range(f: &Field, path: &str, v: &Value) -> Result<(), String> {
    let kind = f.ty();
    let invalid = || format!("The field {path} has an invalid {kind} bound");
    let empty = || format!("The field {path} has an empty {kind} interval");
    let ty = f.ty().trim_end_matches("_range");
    if ty == "ip"
        && let Some(s) = v.as_str()
    {
        if s.split_once('/').is_some_and(|(ip, bits)| {
            packed_ip(ip).is_some()
                && bits
                    .parse::<u8>()
                    .is_ok_and(|bits| bits <= if ip.contains(':') { 128 } else { 32 })
        }) {
            return Ok(());
        }
    }
    let Some(bounds) = v.as_object() else {
        return Err(format!(
            "The field {path} mapped as {kind} must be an array with 'gte', 'gt', 'lte', or 'lt' keys"
        ));
    };
    let valid_key = |key: &String| matches!(key.as_str(), "gt" | "gte" | "lt" | "lte");
    if !bounds.keys().any(valid_key) {
        return Err(format!(
            "The field {path} mapped as {kind} must contain at least one of: gte, gt, lte, lt"
        ));
    }
    if !bounds.keys().all(valid_key) {
        return Err(format!(
            "The field {path} mapped as {kind} must contain only bounds named: gte, gt, lte, lt"
        ));
    }
    let mut field = f.clone();
    field.set_mapping_option("type", Value::from(ty))?;
    let mut lower = None;
    let mut upper = None;
    for (op, v) in bounds.iter().filter(|(_, v)| !v.is_null()) {
        if ty == "date" {
            let text = v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
            if !super::date::date_operand(&text, field.mapping_options()["format"].as_str()) || text.starts_with("now")
            {
                return Err(invalid());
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
        if !numeric(&field, v) {
            return Err(invalid());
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
                return Err(invalid());
            };
            match op.as_str() {
                "gt" => {
                    let Some(n) = ip.checked_add(1) else {
                        return Err(empty());
                    };
                    lo = n;
                }
                "gte" => lo = ip,
                "lt" => {
                    let Some(n) = ip.checked_sub(1) else {
                        return Err(empty());
                    };
                    hi = n;
                }
                _ => hi = ip,
            }
        }
        return if lo <= hi { Ok(()) } else { Err(empty()) };
    }
    let has_interval = match (lower, upper) {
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
    };
    if has_interval { Ok(()) } else { Err(empty()) }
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
    if f.mapping_options()["index"] == false && f.mapping_options()["doc_values"] == false {
        return true;
    }
    if let Some(a) = v.as_array() {
        return a.iter().all(|v| flattened(f, v, path, depth));
    }
    if let Some(o) = v.as_object() {
        return depth <= f.mapping_options()["depth_limit"].as_u64().unwrap_or(20)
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
        &f.mapping_options()["null_value"]
    } else {
        v
    };
    if v.is_null() {
        return true;
    }
    let text = v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
    path.is_some_and(|p| {
        !p.contains('\0')
            && (p.len() + 1 + text.len() <= 32766
                || f.mapping_options()["ignore_above"]
                    .as_u64()
                    .is_some_and(|n| text.encode_utf16().count() as u64 > n))
    })
}
fn geometry(f: &Field, v: &Value) -> bool {
    let max = if f.mapping_options()["ignore_z_value"] == false {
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
        let i = text.find(|c: char| c.is_whitespace() || c == '(').unwrap_or(text.len());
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
            && values.iter().all(|v| v.parse::<f64>().is_ok_and(f64::is_finite));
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
