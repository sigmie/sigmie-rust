use super::{Field, Properties, parse_filter, query::*};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug)]
pub struct Facets {
    pub selection: String,
    pub selection_errors: Vec<Value>,
    pub aggregations: Value,
    pub errors: Vec<Value>,
    pub fields: Vec<String>,
}
#[derive(Clone)]
struct Group {
    field: String,
    scope: String,
    text: String,
}

pub fn parse_facets(props: &Properties, facets: &str, selection: &str) -> Result<Facets, String> {
    let mut selection_errors = vec![];
    let groups = groups(props, selection.trim(), &mut selection_errors);
    let mut errors = vec![];
    let mut aggs = json!({});
    let mut fields = vec![];
    for token in facets.split_whitespace() {
        let (path, param) = token.split_once(':').unwrap_or((token, "10"));
        let Some((field, nesting)) = props.resolve(path) else {
            errors.push(json!({"message":format!("Field {path} does not exist."),"field":path}));
            continue;
        };
        let inner = match buckets(field, path, param, nesting.is_some()) {
            Ok(b) => b,
            Err(message) => {
                errors.push(json!({"message":message,"field":path}));
                continue;
            }
        };
        let bucket = if let Some(n) = nesting {
            let mut scopes: BTreeMap<String, Vec<Group>> = BTreeMap::new();
            scopes.insert(n.into(), vec![]);
            let nested_groups = flatten_for_scope(props, &groups, n);
            for g in &nested_groups {
                let mut scope = g.scope.as_str();
                while !scope.is_empty() && scope != n && !n.starts_with(&format!("{scope}.")) {
                    scope = props.resolve(scope).and_then(|(_, p)| p).unwrap_or("");
                }
                scopes.entry(scope.into()).or_default().push(g.clone());
            }
            let mut sub = inner;
            for (scope, local) in scopes.iter().rev() {
                let filter = scope_query(props, &scope_groups(props, local, scope, Some(path)), scope)?;
                let key = if scope == n || scope.is_empty() {
                    path
                } else {
                    "_nested"
                };
                let filtered = json!({key:{"filter":filter,"aggs":sub}});
                sub = if scope.is_empty() {
                    filtered
                } else {
                    let outer = if Some(scope) == scopes.keys().next() {
                        path
                    } else {
                        "_nested"
                    };
                    json!({outer:{"nested":{"path":scope},"aggs":filtered}})
                };
            }
            sub[path].clone()
        } else {
            let filter = scope_query(props, &scope_groups(props, &groups, "", Some(path)), "")?;
            json!({"filter":filter,"aggs":inner})
        };
        aggs[path] = bucket;
        if !fields.iter().any(|f| f == path) {
            fields.push(path.into());
        }
    }
    Ok(Facets {
        selection: scope_groups(props, &groups, "", None).join(" AND "),
        selection_errors,
        aggregations: if fields.is_empty() { json!([]) } else { aggs },
        errors,
        fields,
    })
}
/// Build facet buckets from a full filter expression, including explicit AND and OR clauses.
pub fn parse_facets_with_filter(props: &Properties, facets: &str, filter: &str) -> Result<Facets, String> {
    let mut result = parse_facets(props, facets, "")?;
    for field in &result.fields {
        let parsed = super::parse_filter_for_facet(props, filter, field)?;
        result.errors.extend(parsed.errors);
        let bucket = &mut result.aggregations[field];
        let Some((_, Some(target))) = props.resolve(field) else {
            bucket["filter"] = parsed.value;
            continue;
        };
        let mut scopes = BTreeMap::<String, Vec<Value>>::new();
        scopes.entry(target.to_owned()).or_default();
        let positive = parsed.value.pointer("/bool/must").and_then(Value::as_array);
        let negative = parsed.value.pointer("/bool/must_not").and_then(Value::as_array);
        let count = positive.map_or(0, Vec::len) + negative.map_or(0, Vec::len);
        let conjuncts = if count > 1 {
            positive
                .into_iter()
                .flatten()
                .map(|q| must(vec![q.clone()]))
                .chain(
                    negative
                        .into_iter()
                        .flatten()
                        .map(|q| boolean(vec![], vec![], vec![q.clone()], vec![])),
                )
                .collect()
        } else {
            vec![parsed.value]
        };
        for mut query in conjuncts {
            let mut scope = Some(target);
            filter_leaf_scopes(&query, props, &mut scope);
            let scope = scope.unwrap_or("");
            trim_nested_wrappers(&mut query, scope);
            scopes.entry(scope.to_owned()).or_default().push(query);
        }
        let mut inner = bucket["aggs"][field]["aggs"].take();
        let outermost = scopes.keys().next().cloned().unwrap();
        for (scope, mut clauses) in scopes.into_iter().rev() {
            let query = match clauses.len() {
                0 => must(vec![match_all()]),
                1 => clauses.pop().unwrap(),
                _ => must(clauses),
            };
            let name = if scope.is_empty() || scope == target {
                field.as_str()
            } else {
                "_nested"
            };
            inner = json!({name:{"filter":query,"aggs":inner}});
            if !scope.is_empty() {
                let name = if scope == outermost { field.as_str() } else { "_nested" };
                inner = json!({name:{"nested":{"path":scope},"aggs":inner}});
            }
        }
        *bucket = inner[field].take();
    }
    Ok(result)
}

fn filter_leaf_scopes<'a>(query: &Value, properties: &Properties, common: &mut Option<&'a str>) {
    if query.pointer("/bool/must_not").is_some() || query.get("match_none").is_some() {
        *common = None;
    } else if let Some(q) = query.pointer("/nested/query") {
        filter_leaf_scopes(q, properties, common);
    } else if let Some(clauses) = query["bool"].as_object() {
        for clause in clauses.values().filter_map(Value::as_array).flatten() {
            filter_leaf_scopes(clause, properties, common);
        }
    } else if query.get("match_all").is_none() {
        let field = query
            .pointer("/exists/field")
            .and_then(Value::as_str)
            .or_else(|| {
                query.get("geo_distance")?.as_object()?.keys().find_map(|k| {
                    let k = k.as_str();
                    if matches!(
                        k,
                        "distance" | "distance_type" | "boost" | "ignore_unmapped" | "validation_method"
                    ) {
                        None
                    } else {
                        Some(k.strip_suffix(".lat").or_else(|| k.strip_suffix(".lon")).unwrap_or(k))
                    }
                })
            })
            .or_else(|| {
                query
                    .as_object()?
                    .values()
                    .next()?
                    .as_object()?
                    .keys()
                    .find(|k| k.as_str() != "boost")
                    .map(String::as_str)
            });
        let leaf = field.and_then(|f| properties.resolve(f)).and_then(|(_, n)| n);
        while let Some(scope) = *common {
            if leaf
                .is_some_and(|path| path == scope || path.strip_prefix(scope).is_some_and(|rest| rest.starts_with('.')))
            {
                break;
            }
            *common = properties.resolve(scope).and_then(|(_, parent)| parent);
        }
    }
}

fn trim_nested_wrappers(query: &mut Value, scope: &str) {
    if let Some(path) = query.pointer("/nested/path").and_then(Value::as_str) {
        if scope == path || scope.strip_prefix(path).is_some_and(|rest| rest.starts_with('.')) {
            *query = query["nested"]["query"].take();
            trim_nested_wrappers(query, scope);
        }
    } else if let Some(clauses) = query.get_mut("bool").and_then(Value::as_object_mut) {
        for clause in clauses.values_mut().filter_map(Value::as_array_mut).flatten() {
            trim_nested_wrappers(clause, scope);
        }
    }
}

fn scope_query(props: &Properties, items: &[String], scope: &str) -> Result<Value, String> {
    if items.is_empty() {
        return Ok(must(vec![match_all()]));
    }
    let ancestors = scope
        .char_indices()
        .filter(|(_, c)| *c == '.')
        .map(|(i, _)| &scope[..i])
        .chain(std::iter::once(scope))
        .filter(|n| props.resolve(n).is_some_and(|(f, _)| f.ty() == "nested"))
        .count();
    let props = props.resolve(scope).map_or(props, |(f, _)| &f.children);
    let mut result = vec![];
    for part in items {
        if part.is_empty() {
            result.push(match_all());
            continue;
        }
        let parsed = parse_filter(props, part)?.strict()?;
        let mut clause = parsed["bool"]["must"].get(0).cloned().unwrap_or(parsed);
        if !scope.is_empty() {
            qualify(&mut clause, scope);
            // Each enclosing braces clause remains a bool when the aggregation enters that nested path.
            for _ in 0..ancestors {
                clause = must(vec![clause]);
            }
        }
        result.push(clause);
    }
    Ok(must(result))
}
fn qualify(value: &mut Value, prefix: &str) {
    if let Some(obj) = value.as_object_mut() {
        for (k, v) in obj {
            match k.as_str() {
                "nested" => {
                    if let Some(p) = v["path"].as_str() {
                        v["path"] = json!(format!("{prefix}.{p}"));
                    }
                    qualify(&mut v["query"], prefix);
                }
                "exists" => {
                    if let Some(f) = v["field"].as_str() {
                        v["field"] = json!(format!("{prefix}.{f}"));
                    }
                }
                "term" | "terms" | "range" | "wildcard" => {
                    if let Some(m) = v.as_object_mut() {
                        for (name, val) in std::mem::take(m) {
                            let name = if k == "terms" && name == "boost" {
                                name
                            } else {
                                format!("{prefix}.{name}")
                            };
                            m.insert(name, val);
                        }
                    }
                }
                "geo_distance" => {
                    if let Some(m) = v.as_object_mut() {
                        for (name, val) in std::mem::take(m) {
                            let name = if matches!(
                                name.as_str(),
                                "distance" | "distance_type" | "boost" | "ignore_unmapped" | "validation_method"
                            ) {
                                name
                            } else {
                                format!("{prefix}.{name}")
                            };
                            m.insert(name, val);
                        }
                    }
                }
                _ => qualify(v, prefix),
            }
        }
    } else if let Some(list) = value.as_array_mut() {
        for child in list {
            qualify(child, prefix);
        }
    }
}
fn scope_groups(props: &Properties, groups: &[Group], root: &str, skip: Option<&str>) -> Vec<String> {
    let mut scoped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut result = vec![];
    for g in groups {
        let text = if skip == Some(g.field.as_str()) {
            String::new()
        } else {
            g.text.clone()
        };
        if g.scope == root || g.scope.is_empty() {
            result.push(text);
        } else {
            scoped.entry(g.scope.clone()).or_default().push(text);
        }
    }
    while let Some((scope, items)) = scoped.pop_last() {
        let parent = props.resolve(&scope).and_then(|(_, p)| p).unwrap_or("");
        let path = relative(&scope, parent);
        let body = items
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" AND ");
        let group = if body.is_empty() {
            String::new()
        } else {
            format!("{path}:{{{body}}}")
        };
        if parent == root || parent.is_empty() {
            result.push(group);
        } else {
            scoped.entry(parent.into()).or_default().push(group);
        }
    }
    result
}
fn relative<'a>(path: &'a str, scope: &str) -> &'a str {
    path.strip_prefix(scope)
        .and_then(|s| s.strip_prefix('.'))
        .unwrap_or(path)
}
fn bucket_count(nested: bool, b: &mut Value) {
    if nested {
        b["aggs"] = json!({"_documents":{"reverse_nested":{}}});
    }
}
fn buckets(f: &Field, path: &str, p: &str, nested: bool) -> Result<Value, String> {
    if let Some(factory) = f.facet_aggregation {
        return factory(path, p);
    }
    let unsupported = || format!("The field '{path}' does not support facets.");
    if f.mapping_options()["doc_values"] == false
        || f.keyword_subfield()
            .is_some_and(|field| field.mapping_options()["doc_values"] == false)
        || f.kind() == "boost"
    {
        return Err(unsupported());
    }
    if f.kind() == "price" {
        let interval = p
            .split(',')
            .next()
            .unwrap_or("")
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.)
            .ok_or("Price histogram interval must be a positive number.")?;
        let mut bucket =
            json!({"histogram":{"field":path,"interval":interval,"min_doc_count":1},"meta":{"interval":interval}});
        bucket_count(nested, &mut bucket);
        return Ok(
            json!({format!("{path}_min"):{"min":{"field":path}},format!("{path}_max"):{"max":{"field":path}},format!("{path}_histogram"):bucket}),
        );
    }
    match f.ty() {
        "integer" | "long" | "float" | "double" | "scaled_float" | "short" | "byte" | "half_float"
        | "unsigned_long" => Ok(json!({path:{"stats":{"field":path}}})),
        "date" | "date_nanos" => {
            let mut present = json!({"filter":exists(path)});
            bucket_count(nested, &mut present);
            Ok(
                json!({format!("{path}_present"):present,path:{"stats":{"field":path,"format":f.mapping_options()["format"].as_str().unwrap_or("strict_date_optional_time||epoch_millis").split("||").next()}}}),
            )
        }
        "keyword" | "text" => {
            let target = f.exact_name(path).ok_or_else(unsupported)?;
            let (size, order) = p.split_once(',').map_or((p, None), |(s, o)| (s, Some(o)));
            let size = size
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0 && size.bytes().all(|b| b.is_ascii_digit()));
            let Some(size) = size.filter(|_| order.is_none_or(|o| matches!(o, "asc" | "desc"))) else {
                return Err(
                    "Term facet parameters require a positive integer size and optional asc or desc order.".into(),
                );
            };
            let mut b = json!({"terms":{"field":target,"size":size}});
            bucket_count(nested, &mut b);
            if let Some(o) = order {
                b["terms"]["order"] = json!({"_key":o});
            } else if nested {
                b["terms"]["order"] = json!([{"_documents":"desc"},{"_key":"asc"}]);
            }
            Ok(json!({path:b}))
        }
        _ => Err(unsupported()),
    }
}
fn groups(props: &Properties, s: &str, errors: &mut Vec<Value>) -> Vec<Group> {
    let (tokens, paren) = lex(s);
    if tokens
        .iter()
        .any(|v| v.eq_ignore_ascii_case("AND") || v.eq_ignore_ascii_case("OR"))
    {
        errors.push(json!({"message":format!("Facet filter string cannot contain logical operators (AND, OR, AND NOT): '{s}'")}));
    }
    if paren {
        errors.push(json!({"message":format!("Facet filter string cannot contain parenthetic expressions: '{s}'")}));
    }
    if !errors.is_empty() {
        return vec![];
    }
    struct Selection {
        negated: bool,
        full: String,
        local: String,
        scope: String,
    }
    let mut by_field: Vec<(String, Vec<Selection>)> = vec![];
    let mut nots = 0;
    for t in tokens {
        if t.eq_ignore_ascii_case("NOT") {
            nots += 1;
            continue;
        }
        let neg = nots % 2 != 0;
        let full = format!("{}{}", "NOT ".repeat(nots), t);
        nots = 0;
        let (path, local, scope) = selection_field(props, &t, "");
        if props.resolve(&path).is_none() && path != "_id" {
            errors.push(json!({"message":format!("Facet field '{path}' was not found."),"field":path}));
            continue;
        }
        match parse_filter(props, &full) {
            Err(e) => {
                errors.push(json!({"message":e}));
                continue;
            }
            Ok(p) if !p.errors.is_empty() => {
                errors.extend(p.errors);
                continue;
            }
            _ => (),
        }
        let i = by_field.iter().position(|(k, _)| k == &path).unwrap_or_else(|| {
            by_field.push((path, vec![]));
            by_field.len() - 1
        });
        by_field[i].1.push(Selection {
            negated: neg,
            full,
            local,
            scope,
        });
    }
    let mut out = vec![];
    for (field, vals) in by_field {
        let disj = props.resolve(&field).is_some_and(|(f, _)| f.disjunctive);
        let join = if disj { " OR " } else { " AND " };
        let scoped = vals
            .iter()
            .filter(|v| !v.negated)
            .map(|v| v.scope.as_str())
            .min()
            .filter(|s| !s.is_empty());
        if let Some(scope) = scoped {
            let positive: Vec<_> = vals.iter().filter(|v| !v.negated).collect();
            let wrap_compound = positive.len() > 1;
            let texts = positive
                .into_iter()
                .map(|v| {
                    if v.scope == scope {
                        if wrap_compound && lex(&v.local).0.len() > 1 {
                            format!("({})", v.local)
                        } else {
                            v.local.clone()
                        }
                    } else {
                        format!("{}:{{{}}}", relative(&v.scope, scope), v.local)
                    }
                })
                .collect::<Vec<_>>();
            out.push(Group {
                field: field.clone(),
                scope: scope.into(),
                text: format!("({})", texts.join(join)),
            });
        }
        let root: Vec<_> = vals.iter().filter(|v| v.negated || scoped.is_none()).collect();
        if root.is_empty() {
            continue;
        }
        let parts = if disj {
            let pos = root
                .iter()
                .filter(|v| !v.negated)
                .map(|v| v.full.as_str())
                .collect::<Vec<_>>()
                .join(join);
            let mut neg = root
                .iter()
                .filter(|v| v.negated)
                .map(|v| v.full.clone())
                .collect::<Vec<_>>();
            if neg.is_empty() {
                pos
            } else {
                if !pos.is_empty() {
                    neg.insert(0, format!("({pos})"));
                }
                neg.join(" AND ")
            }
        } else {
            root.iter().map(|v| v.full.as_str()).collect::<Vec<_>>().join(join)
        };
        out.push(Group {
            field,
            scope: String::new(),
            text: format!("({parts})"),
        });
    }
    out
}
fn selection_field(props: &Properties, input: &str, parent: &str) -> (String, String, String) {
    let op = input.find([':', '>', '<']).unwrap_or(input.len());
    let name = &input[..op];
    let rest = &input[op..];
    let relative_path = if parent.is_empty() {
        name.into()
    } else {
        format!("{parent}.{name}")
    };
    let path = if props.resolve(&relative_path).is_some() || !name.starts_with(&format!("{parent}.")) {
        relative_path
    } else {
        name.into()
    };
    if let Some(body) = rest.strip_prefix(":{").and_then(|s| s.strip_suffix('}'))
        && props.resolve(&path).is_some_and(|(f, _)| f.ty() == "nested")
    {
        let (children, _) = lex(body);
        if children.len() == 1 {
            return selection_field(props, &children[0], &path);
        }
        return (path.clone(), body.trim().into(), path);
    }
    let scope = props.resolve(&path).and_then(|(_, s)| s).unwrap_or("").to_owned();
    let local = format!("{}{rest}", relative(&path, &scope));
    (path, local, scope)
}
fn lex(s: &str) -> (Vec<String>, bool) {
    let mut tokens = vec![];
    let mut current = String::new();
    let mut quote = None;
    let mut depth = 0u32;
    let mut paren = false;
    let mut iter = s.chars().peekable();
    while let Some(c) = iter.next() {
        if let Some(q) = quote {
            current.push(c);
            if c == '\\' {
                if let Some(next) = iter.next() {
                    current.push(next);
                }
            } else if q == c {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            '(' | ')' => paren = true,
            c if c.is_whitespace() && depth == 0 => {
                while iter.peek().is_some_and(|c| c.is_whitespace()) {
                    iter.next();
                }
                if current.ends_with([':', '<', '>'])
                    || current.ends_with("<=")
                    || current.ends_with(">=")
                    || iter.peek().is_some_and(|c| matches!(c, ':' | '<' | '>'))
                {
                    continue;
                }
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
                continue;
            }
            _ => (),
        }
        current.push(c);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    (tokens, paren)
}

fn flatten_for_scope(props: &Properties, groups: &[Group], target: &str) -> Vec<Group> {
    let mut out = vec![];
    for group in groups {
        if group.field != group.scope || !target.starts_with(&format!("{}.", group.scope)) {
            out.push(group.clone());
            continue;
        }
        let text = group
            .text
            .strip_prefix('(')
            .and_then(|v| v.strip_suffix(')'))
            .unwrap_or(&group.text);
        let (tokens, _) = lex(text);
        if tokens
            .iter()
            .any(|t| t.eq_ignore_ascii_case("OR") || t.eq_ignore_ascii_case("NOT"))
        {
            out.push(group.clone());
            continue;
        }
        for token in tokens.into_iter().filter(|t| !t.eq_ignore_ascii_case("AND")) {
            let (field, text, scope) = selection_field(props, &token, &group.scope);
            out.push(Group { field, text, scope });
        }
    }
    out
}
