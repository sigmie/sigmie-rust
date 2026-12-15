use super::{Field, Properties, SearchDiagnostic, SearchError, query::*};
use serde_json::{Value, json};
use std::net::IpAddr;

#[derive(Clone, Debug)]
pub struct Parsed {
    pub value: Value,
    pub errors: Vec<Value>,
}
impl Parsed {
    pub fn strict(self) -> Result<Value, String> {
        self.into_strict_value().map_err(|error| error.to_string())
    }

    pub(super) fn into_strict_value(self) -> Result<Value, SearchError> {
        reject_errors(&self.errors)?;
        Ok(self.value)
    }
}

pub(super) fn reject_errors(errors: &[Value]) -> Result<(), SearchError> {
    match errors.first() {
        Some(error) => Err(SearchError::Diagnostic(SearchDiagnostic::from_raw(error))),
        None => Ok(()),
    }
}

pub fn parse_filter(props: &Properties, input: &str) -> Result<Parsed, String> {
    parse(props, input, None)
}

/// Parse one field condition and return its engine clause, or null when the field is unknown.
pub fn parse_filter_clause(props: &Properties, input: &str) -> Result<Parsed, String> {
    let mut clause = parse_filter(props, input)?;
    let unknown = clause
        .errors
        .iter()
        .any(|e| e["field"].as_str().is_some_and(|field| props.resolve(field).is_none()));
    let mut terms = clause.value["bool"]["must"].take();
    if unknown {
        clause.value = Value::Null;
    } else if let Some(terms) = terms.as_array_mut().filter(|terms| terms.len() == 1) {
        clause.value = terms.pop().unwrap();
    } else {
        return Err("Expected one filter condition.".into());
    }
    Ok(clause)
}

pub fn parse_inclusive_range(props: &Properties, input: &str) -> Result<Parsed, String> {
    let clause = parse_filter_clause(props, input)?;
    let mut query = &clause.value;
    while let Some(inner) = query.pointer("/nested/query") {
        query = inner;
    }
    let both = query["range"].as_object().is_some_and(|fields| {
        fields
            .values()
            .any(|bounds| bounds.get("gte").is_some() && bounds.get("lte").is_some())
    });
    if !both {
        return Err(format!("Invalid inclusive range '{input}'."));
    }
    Ok(clause)
}

/// Parse a filter used to count a facet's buckets, omitting selections on that facet.
pub fn parse_filter_for_facet(props: &Properties, input: &str, facet: &str) -> Result<Parsed, String> {
    if props.resolve(facet).is_none() {
        return Err(format!("Field {facet} does not exist."));
    }
    parse(props, input, Some(facet))
}

fn parse(props: &Properties, input: &str, facet: Option<&str>) -> Result<Parsed, String> {
    let mut p = Parser {
        props,
        input,
        pos: 0,
        errors: vec![],
        facet,
        constraints: 0,
    };
    let value = p.expression("", None, 0)?;
    p.space();
    if p.pos != input.len() {
        return Err(p.syntax());
    }
    Ok(Parsed {
        value,
        errors: p.errors,
    })
}
struct Parser<'a> {
    props: &'a Properties,
    input: &'a str,
    pos: usize,
    errors: Vec<Value>,
    facet: Option<&'a str>,
    constraints: usize,
}
impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.input[self.pos..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }
    fn space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.advance();
        }
    }
    fn syntax(&self) -> String {
        format!("Invalid filter string: '{}'", self.input.trim())
    }
    fn delimiters(&self) -> String {
        format!("Invalid filter: unbalanced delimiters in '{}'.", self.input.trim())
    }
    fn word(&mut self, word: &str) -> bool {
        self.space();
        let s = self.rest();
        if s.get(..word.len()).is_some_and(|p| p.eq_ignore_ascii_case(word))
            && s[word.len()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || c == '(')
            && !s[word.len()..].trim_start().starts_with([':', '<', '>', '.'])
        {
            self.pos += word.len();
            self.space();
            true
        } else {
            false
        }
    }
    fn expression(&mut self, scope: &str, end: Option<char>, depth: u32) -> Result<Value, String> {
        Self::depth(depth)?;
        self.space();
        if self.peek() == end {
            if end.is_some() {
                self.advance();
            }
            return Ok(must(vec![match_all()]));
        }
        let start_constraints = self.constraints;
        let mut alternatives = vec![];
        loop {
            let constraints = self.constraints;
            let mut positive = vec![];
            let mut negative = vec![];
            let mut negate = false;
            loop {
                let errors = self.errors.len();
                let q = self.factor(scope, depth + u32::from(negate))?;
                if !negate {
                    positive.push(q);
                } else if errors < self.errors.len() {
                    positive.push(match_none());
                } else if q.get("match_all").is_some() && self.facet.is_some() {
                    positive.push(q);
                } else {
                    negative.push(q);
                }
                if !self.word("AND") {
                    break;
                }
                negate = self.word("NOT");
            }
            alternatives.push((
                boolean(positive, vec![], negative, vec![]),
                self.constraints > constraints,
            ));
            if !self.word("OR") {
                break;
            }
        }
        if self.peek() != end {
            return Err(
                if self.peek().is_none() || matches!(self.peek(), Some(')' | ']' | '}')) {
                    self.delimiters()
                } else {
                    self.syntax()
                },
            );
        }
        if end.is_some() {
            self.advance();
        }
        Ok(if alternatives.len() == 1 {
            alternatives.pop().unwrap().0
        } else if self.facet.is_some() && alternatives.iter().any(|(_, constrained)| !constrained) {
            self.constraints = start_constraints;
            must(vec![match_all()])
        } else {
            should(alternatives.into_iter().map(|(query, _)| query).collect())
        })
    }
    fn depth(depth: u32) -> Result<(), String> {
        if depth > 32 {
            Err("Nesting level exceeded. Max nesting level is 32.".into())
        } else {
            Ok(())
        }
    }
    fn factor(&mut self, scope: &str, depth: u32) -> Result<Value, String> {
        Self::depth(depth)?;
        self.space();
        if self.word("NOT") {
            let errors = self.errors.len();
            let q = self.factor(scope, depth + 1)?;
            return Ok(if errors < self.errors.len() {
                match_none()
            } else if self.facet.is_some() && q.get("match_all").is_some() {
                q
            } else {
                boolean(vec![], vec![], vec![q], vec![])
            });
        }
        if self.peek() == Some('(') {
            self.advance();
            let constraints = self.constraints;
            let group = self.expression(scope, Some(')'), depth + 1)?;
            return Ok(if self.facet.is_some() && constraints == self.constraints {
                match_all()
            } else {
                group
            });
        }
        let start = self.pos;
        while self.peek().is_some_and(|c| {
            c.is_alphanumeric() || matches!(c, '_' | '@' | '.' | '-') || !c.is_ascii() && !c.is_whitespace()
        }) {
            self.advance();
        }
        let key = &self.input[start..self.pos];
        self.space();
        let op = match self.peek() {
            Some(':') => {
                self.advance();
                ":"
            }
            Some('<' | '>') => {
                let i = self.pos;
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                }
                &self.input[i..self.pos]
            }
            _ => {
                return Ok(self.bad(start, None));
            }
        };
        self.space();
        let relative = if scope.is_empty() {
            self.props.qualified(key).into_owned()
        } else {
            format!("{scope}.{key}")
        };
        let path = if self.props.resolve(&relative).is_some() || !key.starts_with(&format!("{scope}.")) {
            relative
        } else {
            key.into()
        };
        let resolved = self.props.resolve(&path);
        if op == ":" && self.peek() == Some('{') {
            self.advance();
            self.space();
            let empty = self.peek() == Some('}');
            let errors = self.errors.len();
            let constraints = self.constraints;
            let inner = self.expression(&path, Some('}'), depth + 1)?;
            if !resolved.is_some_and(|(f, _)| f.ty() == "nested") {
                self.errors.truncate(errors);
                self.constraints = constraints + 1;
                self.errors
                    .push(json!({"message":format!("Field '{key}' isn't a nested field.")}));
                return Ok(match_none());
            }
            if self.facet.is_some() && !empty && self.constraints == constraints {
                return Ok(match_all());
            }
            if empty {
                self.constraints += 1;
            }
            return Ok(nested(&path, inner));
        }
        let operands_start = self.pos;
        let builtin = key == "_id" && scope.is_empty() && op == ":";
        let split_range = op == ":" && !builtin;
        let list = self.peek() == Some('[');
        let mut vals = vec![];
        let mut between = false;
        if list {
            self.advance();
            loop {
                self.space();
                match self.peek() {
                    Some(']') => {
                        self.advance();
                        break;
                    }
                    None | Some(')' | '}') => return Err(self.delimiters()),
                    Some(',') => {
                        self.advance();
                        continue;
                    }
                    _ => (),
                }
                let value_start = self.pos;
                vals.push(self.operand(true, false)?);
                self.space();
                if !matches!(self.peek(), Some(']' | ',')) && self.peek().is_some() {
                    while self.peek().is_some_and(|c| !matches!(c, ',' | ']')) {
                        self.advance();
                    }
                    let value = self.input[value_start..self.pos].trim();
                    self.errors
                        .push(json!({"message":format!("Invalid list item '{value}'.")}));
                    while self.peek().is_some_and(|c| c != ']') {
                        self.advance();
                    }
                    if self.advance() != Some(']') {
                        return Err(self.delimiters());
                    }
                    self.constraints += 1;
                    return Ok(match_none());
                }
            }
        } else {
            vals.push(self.operand(false, split_range)?);
            if split_range && self.rest().starts_with("..") {
                self.pos += 2;
                vals.push(self.operand(false, false)?);
                between = true;
            }
        }
        let geo_pair = if !list && op == ":" && self.peek() == Some('[') {
            self.advance();
            let coords = self.rest().find(']').ok_or_else(|| self.delimiters())?;
            let pair = &self.rest()[..coords];
            self.pos += coords + 1;
            Some(pair)
        } else {
            None
        };
        if between {
            let accepts = |v: &str| {
                let v = v.trim_start_matches(['+', '-']);
                v.starts_with(['\'', '"'])
                    || v.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    || v.starts_with('.')
                    || v.starts_with("now")
                        && resolved.is_some_and(|(f, _)| matches!(f.ty(), "date" | "date_nanos" | "date_range"))
            };
            let ip = resolved.is_some_and(|(f, _)| matches!(f.ty(), "ip" | "ip_range"))
                && vals.iter().all(|v| decode(v, false).parse::<IpAddr>().is_ok());
            if !ip && !vals.iter().all(|v| accepts(v)) {
                between = false;
                vals = vec![&self.input[operands_start..self.pos]];
            }
        }
        if key.is_empty() || vals.iter().any(|v| v.is_empty()) || list && op != ":" {
            return Ok(self.bad(start, None));
        }
        if builtin {
            if geo_pair.is_some() {
                return Ok(self.bad(start, None));
            }
            self.constraints += 1;
            if !list && vals[0] == "*" {
                return Ok(exists("_id"));
            }
            return Ok(ids(vals
                .into_iter()
                .map(|s| decode(s, false))
                .filter(|id| !id.is_empty())
                .map(Value::String)
                .collect()));
        }
        let Some((field, nesting)) = resolved else {
            return Ok(self.bad(
                start,
                Some(json!({"message":format!("Field {key} does not exist."),"field":key})),
            ));
        };
        let wrap = |q| match nesting {
            Some(n) if n != scope => nested(n, q),
            _ => q,
        };
        if op == ":" && !list && vals[0] == "*" && !between {
            let query = wrap(if field.ty() == "nested" {
                nested(&path, match_all())
            } else {
                exists(&path)
            });
            return Ok(self.retain(&path, query));
        }
        let Some(mut target) = field.filter_name(&path) else {
            return Ok(self.bad(
                start,
                Some(json!({"message":format!("Field {key} is not filterable."),"field":key})),
            ));
        };
        if let Some(pair) = geo_pair {
            let distance = vals[0];
            let Some((lat, lon)) = pair.split_once(',') else {
                return Ok(self.bad(start, None));
            };
            let (lat, lon) = (lat.trim(), lon.trim());
            let unit = ["nmi", "km", "cm", "mm", "mi", "yd", "ft", "in", "m"]
                .into_iter()
                .find(|u| distance.ends_with(u));
            let amount = unit
                .and_then(|u| distance.strip_suffix(u))
                .and_then(|n| n.parse::<f64>().ok());
            if !matches!(field.ty(), "geo_point" | "geo_shape" | "alias") {
                self.errors
                    .push(json!({"message":format!("Field {key} does not support geo distance filters.")}));
                self.constraints += 1;
                return Ok(match_none());
            }
            if !amount.is_some_and(|v| v >= 0.0 && v.is_finite())
                || !lat.parse::<f64>().ok().is_some_and(|n| n.abs() <= 90.)
                || !lon.parse::<f64>().ok().is_some_and(|n| n.abs() <= 180.)
            {
                self.errors
                    .push(json!({"message":format!("Invalid distance or coordinates for field {key}.")}));
                self.constraints += 1;
                return Ok(match_none());
            }
            if amount == Some(0.) {
                self.constraints += 1;
                return Ok(match_none());
            }
            let query = wrap(geo_distance(&target, distance, json!(lat), json!(lon)));
            return Ok(self.retain(&path, query));
        }
        if matches!(
            field.ty(),
            "object"
                | "nested"
                | "dense_vector"
                | "knn_vector"
                | "geo_point"
                | "geo_shape"
                | "shape"
                | "point"
                | "binary"
                | "rank_feature"
                | "histogram"
                | "percolator"
        ) {
            return Ok(self.bad(
                start,
                Some(json!({"message":format!("Field {key} of type {} does not support scalar filters.",field.ty())})),
            ));
        }
        let glob = !list && !between && op == ":" && active_star(vals[0]);
        if glob
            && !matches!(
                field.ty(),
                "text"
                    | "match_only_text"
                    | "keyword"
                    | "constant_keyword"
                    | "wildcard"
                    | "flattened"
                    | "flat_object"
                    | "version"
                    | "alias"
            )
        {
            self.errors
                .push(json!({"message":format!("Field {key} does not support wildcard filters.")}));
            self.constraints += 1;
            return Ok(match_none());
        }
        let range_op = between || op != ":";
        if range_op && field.kind() == "identifier" {
            target = format!("{path}.sortable");
        }
        let mut values = vec![];
        for raw in vals {
            let val = decode(raw, glob);
            let epoch = if matches!(field.ty(), "date" | "date_nanos" | "date_range") {
                raw.parse::<i64>().ok()
            } else {
                None
            };
            if epoch.is_some_and(|n| (1000..=9999).contains(&n)) {
                return Ok(self.bad(start,Some(json!({"message":format!("Ambiguous date filter value '{val}' for field {key}. Quote it for the year (\"{val}\"), or use epoch milliseconds.")}))));
            }
            if epoch.is_none() && !valid_operand(field, &val, range_op, true) {
                return Ok(self.bad(
                    start,
                    Some(json!({"message":format!("Invalid {} filter value '{val}' for field {key}.",field.ty())})),
                ));
            }
            values.push(if let Some(e) = epoch {
                json!(e)
            } else if !list && !range_op && matches!(raw, "true" | "false") {
                json!(raw == "true")
            } else {
                json!(val)
            });
        }
        let clause = if list {
            terms(&target, &values)
        } else if between {
            range(&target, [(">=", values.remove(0)), ("<=", values.remove(0))])
        } else if op != ":" {
            range(&target, [(op, values.remove(0))])
        } else if glob {
            wildcard(&target, values[0].as_str().unwrap_or_default())
        } else {
            term(&target, values.remove(0))
        };
        Ok(self.retain(&path, wrap(clause)))
    }
    fn operand(&mut self, list: bool, split_range: bool) -> Result<&'a str, String> {
        let i = self.pos;
        if let Some(q @ ('\'' | '"')) = self.peek() {
            self.advance();
            while let Some(c) = self.advance() {
                if c == '\\' {
                    self.advance();
                } else if c == q {
                    return Ok(&self.input[i..self.pos]);
                }
            }
            return Err(self.delimiters());
        }
        while let Some(c) = self.peek() {
            if c.is_whitespace()
                || matches!(c, '[' | ']' | '}' | ')' | '(' | '{')
                || list && c == ','
                || split_range && self.rest().starts_with("..")
            {
                break;
            }
            self.advance();
        }
        Ok(&self.input[i..self.pos])
    }
    fn bad(&mut self, start: usize, detail: Option<Value>) -> Value {
        self.constraints += 1;
        if let Some(e) = detail {
            self.errors.push(e);
        }
        self.errors.push(
            json!({"message":format!("Filter string '{}' couldn't be parsed.",self.input[start..self.pos].trim())}),
        );
        match_none()
    }

    fn retain(&mut self, path: &str, query: Value) -> Value {
        if self.facet == Some(path) {
            match_all()
        } else {
            self.constraints += 1;
            query
        }
    }
}
fn active_star(s: &str) -> bool {
    let mut escaped = false;
    for c in s.chars() {
        if c == '*' && !escaped {
            return true;
        }
        escaped = c == '\\' && !escaped;
    }
    false
}
fn decode(s: &str, glob: bool) -> String {
    let quoted = s.starts_with(['\'', '"']) && s.len() >= 2;
    let s = if quoted { &s[1..s.len() - 1] } else { s };
    let mut result = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && chars
                .peek()
                .is_some_and(|n| matches!(n, '\'' | '"' | '\\') || !glob && *n == '*')
        {
            let next = chars.next().unwrap();
            if glob && next == '\\' {
                result.push(next);
            }
            result.push(next);
        } else {
            if glob && c == '\\' && !matches!(chars.peek(), Some('*' | '?')) {
                result.push(c);
            }
            result.push(c);
        }
    }
    result
}
pub(super) fn valid(f: &Field, s: &str, range: bool) -> bool {
    valid_operand(f, s, range, false)
}

fn valid_operand(f: &Field, s: &str, range: bool, allow_numeric_padding: bool) -> bool {
    let ty = f.ty();
    match ty {
        "boolean" => matches!(s, "true" | "false"),
        "byte" | "short" | "integer" | "long" | "token_count" | "unsigned_long" | "half_float" | "float" | "double"
        | "scaled_float" | "integer_range" | "long_range" | "float_range" | "double_range" => {
            let s = if allow_numeric_padding { s.trim_ascii() } else { s };
            let Some(v) = s.parse::<f64>().ok().filter(|v| v.is_finite()) else {
                return false;
            };
            match ty {
                "byte" => (-128.0..=127.0).contains(&v),
                "short" => (-32768.0..=32767.0).contains(&v),
                "integer" | "integer_range" => {
                    (i32::MIN as f64..=i32::MAX as f64).contains(&v) && (!ty.ends_with("_range") || integral(s))
                }
                "long" | "long_range" => {
                    (s.parse::<i64>().is_ok() || v.abs() < 2f64.powi(63)) && (!ty.ends_with("_range") || integral(s))
                }
                "unsigned_long" => s.parse::<u64>().is_ok(),
                "half_float" => v.abs() < 65520.,
                "float" => range || (v as f32).is_finite(),
                "float_range" => (v as f32).is_finite(),
                _ => true,
            }
        }
        "ip" | "ip_range" => {
            let (address, mask) = s.split_once('/').map_or((s, None), |(a, b)| (a, Some(b)));
            address.parse::<IpAddr>().is_ok_and(|ip| {
                mask.is_none_or(|m| {
                    ty == "ip" && !range && m.parse::<u8>().is_ok_and(|n| n <= if ip.is_ipv4() { 32 } else { 128 })
                })
            })
        }
        "date" | "date_nanos" | "date_range" => super::date::date_operand(s, f.mapping_options()["format"].as_str()),
        _ => true,
    }
}
fn integral(s: &str) -> bool {
    let (mantissa, exponent) = s.split_once(['e', 'E']).unwrap_or((s, "0"));
    let fraction = mantissa.split_once('.').map_or("", |(_, f)| f);
    let decimals = fraction.len() as i64;
    let zeros = mantissa.trim_end_matches('0').len();
    mantissa.chars().all(|c| "0.-+".contains(c))
        || exponent.parse::<i64>().unwrap_or(0) >= decimals - (mantissa.len() - zeros) as i64
}
