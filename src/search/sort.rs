use super::{Parsed, Properties};
use serde_json::{Value, json};

pub fn parse_sort_bytes(props:&Properties,input:&[u8])->Parsed {
    match std::str::from_utf8(input) {
        Ok(input)=>parse_sort(props,input),
        Err(_)=>Parsed{value:json!([]),errors:vec![json!({"message":"Sort expression contains invalid UTF-8."})]},
    }
}

pub fn parse_sort(props: &Properties, input: &str) -> Parsed {
    let mut bracket = false;
    let input: String = input
        .chars()
        .filter(|&c| {
            if c == '[' {
                bracket = true;
            }
            if c == ']' {
                bracket = false;
            }
            !bracket || !c.is_whitespace()
        })
        .collect();
    let mut sort = vec![];
    let mut errors = vec![];
    if input.trim().is_empty() {
        sort.push(json!("_score"));
    }
    for token in input.split_whitespace() {
        let value = sort_token(props, &input, token);
        match value {
            Ok(v) => sort.push(v),
            Err(error) => errors.push(error),
        }
    }
    Parsed {
        value: json!(sort),
        errors,
    }
}
fn sort_token(props: &Properties, input: &str, token: &str) -> Result<Value, Value> {
    if matches!(token, "_score" | "_doc") {
        return Ok(json!(token));
    }
    if matches!(token, "asc" | "desc") && props.resolve(token).is_none() {
        return Err(
            json!({"message":format!("Invalid sort '{input}': attach the direction to its field with a colon, e.g. 'field:{token}' (not 'field {token}'). Use 'field:asc' or 'field:desc', and separate multiple sorts with spaces, e.g. 'price:asc name:desc'."),"token":token}),
        );
    }
    if let Some((field, position)) = token.split_once('[')
        && !field.is_empty()
        && field.chars().all(|c| c.is_alphanumeric() || "_@.-".contains(c) || !c.is_ascii() && !c.is_whitespace())
        && let Some((coords, options)) = position.split_once("]:")
        && let Some((lat, lon)) = coords.split_once(',')
        && let Some((unit, order)) = options.split_once(':')
        && [unit, order].iter().all(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'))
        && [lat, lon].iter().all(|s| s.parse::<f64>().is_ok() && s.bytes().any(|b| b.is_ascii_digit()))
    {
        let field = props.qualified(field);
        let field = field.as_ref();
        let Some((_, nested)) = props.resolve(field).filter(|(f, _)| f.ty() == "geo_point") else {
            return Err(
                json!({"message":format!("Field {field} is not a geo point."),"field":field}),
            );
        };
        let nested = nested.or(props.nested_scope());
        let meters = match unit {
            "km" => 1000.,
            "m" => 1.,
            "cm" => 0.01,
            "mm" => 0.001,
            "mi" => 1609.344,
            "yd" => 0.9144,
            "ft" => 0.3048,
            "in" => 0.0254,
            "nmi" => 1852.,
            _ => {
                return Err(
                    json!({"message":format!("Invalid unit '{unit}' for geo distance sort."),"unit":unit}),
                );
            }
        };
        if !matches!(order, "asc" | "desc") {
            return Err(
                json!({"message":format!("Invalid order '{order}' for geo distance sort."),"order":order}),
            );
        }
        let (latitude, longitude) = (
            lat.parse::<f64>().unwrap_or(f64::NAN),
            lon.parse::<f64>().unwrap_or(f64::NAN),
        );
        if !((-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude)) {
            return Err(
                json!({"message":"Invalid latitude or longitude for geo distance sort.","latitude":lat,"longitude":lon}),
            );
        }
        if field == "order" && order != "asc" || field == "unit" && unit != "m" {
            return Ok(
                json!({"_script":{"type":"number","order":order,"script":{"source":GEO_SORT,"params":{"field":field,"lat":latitude,"lon":longitude,"ascending":order=="asc","meters":meters}}}}),
            );
        }
        let mut geo = json!({"order":order,"unit":unit,"ignore_unmapped":true});
        geo[field] = if field == "nested" {
            json!([longitude, latitude])
        } else {
            json!({"lat":latitude,"lon":longitude})
        };
        if let Some(n) = nested {
            geo["nested"] = json!({"path":n});
        }
        return Ok(json!({"_geo_distance":geo}));
    }
    let (field, direction) = token.split_once(':').unwrap_or((token, "asc"));
    if field == "_score" {
        return match direction {
            "desc" => Ok(json!({"_score":"desc"})),
            _ => Err(
                json!({"message":if direction=="asc"{"_score cannot be sorted in ascending order. Use '_score:desc' or '_score' instead.".into()}else{format!("Invalid direction '{direction}' for _score. Use 'desc' or omit direction.")},"field":field,"direction":direction}),
            ),
        };
    }
    if !matches!(direction, "asc" | "desc") {
        return Err(
            json!({"message":format!("Invalid direction '{direction}' for field '{field}'. Use 'asc' or 'desc'."),"field":field,"direction":direction}),
        );
    }
    if field == "_doc" {
        return Ok(json!({field:direction}));
    }
    let field = props.qualified(field);
    let field = field.as_ref();
    let (f, scope) = props
        .resolve(field)
        .ok_or_else(|| json!({"message":format!("Field {field} does not exist."),"field":field}))?;
    let name = f.sort_name(field).ok_or_else(
        || json!({"message":format!("Field {field} is not sortable."),"field":field}),
    )?;
    Ok(if let Some(scope) = scope.or(props.nested_scope()) {
        json!({name:{"nested":{"path":scope},"order":direction}})
    } else {
        json!({name:direction})
    })
}
const GEO_SORT: &str = r#"def points = doc[params.field];
if (points.size() == 0) return Double.POSITIVE_INFINITY;
double best = params.ascending ? Double.POSITIVE_INFINITY : 0.0;
for (def point : points) {
    double a = Math.sin(Math.toRadians(point.lat - params.lat) / 2);
    double b = Math.sin(Math.toRadians(point.lon - params.lon) / 2);
    double h = a*a + Math.cos(Math.toRadians(params.lat))*Math.cos(Math.toRadians(point.lat))*b*b;
    double distance = 12742017.5428 * Math.asin(Math.min(1.0, Math.sqrt(h)));
    best = params.ascending ? Math.min(best, distance) : Math.max(best, distance);
}
return best / params.meters;"#;
