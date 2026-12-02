use super::{Parsed, Properties};
use serde_json::{Value, json};

pub fn parse_sort_bytes(props: &Properties, input: &[u8]) -> Parsed {
    match std::str::from_utf8(input) {
        Ok(input) => parse_sort(props, input),
        Err(_) => Parsed {
            value: json!([]),
            errors: vec![json!({"message": "Sort expression contains invalid UTF-8."})],
        },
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
        match sort_token(props, &input, token) {
            Ok(value) => sort.push(value),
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
        let message = format!(
            "Invalid sort '{input}': attach the direction to its field with a colon, e.g. 'field:{token}' \
             (not 'field {token}'). Use 'field:asc' or 'field:desc', and separate multiple sorts with spaces, \
             e.g. 'price:asc name:desc'."
        );
        return Err(json!({"message": message, "token": token}));
    }
    if let Some(distance) = GeoDistanceSort::parse(token) {
        return distance.clause(props);
    }
    let (field, direction) = token.split_once(':').unwrap_or((token, "asc"));
    if field == "_score" {
        if direction == "desc" {
            return Ok(json!({"_score": "desc"}));
        }
        let message = match direction {
            "asc" => "_score cannot be sorted in ascending order. Use '_score:desc' or '_score' instead.".into(),
            _ => format!("Invalid direction '{direction}' for _score. Use 'desc' or omit direction."),
        };
        return Err(json!({"message": message, "field": field, "direction": direction}));
    }
    if !matches!(direction, "asc" | "desc") {
        let message = format!("Invalid direction '{direction}' for field '{field}'. Use 'asc' or 'desc'.");
        return Err(json!({"message": message, "field": field, "direction": direction}));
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

struct GeoDistanceSort<'a> {
    field: &'a str,
    latitude: (&'a str, f64),
    longitude: (&'a str, f64),
    unit: &'a str,
    order: &'a str,
}

impl<'a> GeoDistanceSort<'a> {
    fn parse(token: &'a str) -> Option<Self> {
        let (field, rest) = token.split_once('[')?;
        let (coordinates, options) = rest.split_once("]:")?;
        let (latitude, longitude) = coordinates.split_once(',')?;
        let (unit, order) = options.split_once(':')?;

        let field_character = |c: char| {
            c.is_alphanumeric() || "_@.-".contains(c) || (!c.is_ascii() && !c.is_whitespace())
        };
        let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
        if field.is_empty() || !field.chars().all(field_character) || !word(unit) || !word(order) {
            return None;
        }
        fn coordinate(text: &str) -> Option<(&str, f64)> {
            let number = text.parse().ok()?;
            text.bytes().any(|byte| byte.is_ascii_digit()).then_some((text, number))
        }
        Some(Self {
            field,
            latitude: coordinate(latitude)?,
            longitude: coordinate(longitude)?,
            unit,
            order,
        })
    }

    fn clause(self, props: &Properties) -> Result<Value, Value> {
        let (field, unit, order) = (self.field, self.unit, self.order);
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
        let (lat, latitude) = self.latitude;
        let (lon, longitude) = self.longitude;
        if !((-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude)) {
            return Err(
                json!({"message":"Invalid latitude or longitude for geo distance sort.","latitude":lat,"longitude":lon}),
            );
        }
        if field == "order" && order != "asc" || field == "unit" && unit != "m" {
            return Ok(
                json!({"_script": {
                    "type": "number",
                    "order": order,
                    "script": {
                        "source": GEO_SORT,
                        "params": {"field": field, "lat": latitude, "lon": longitude,
                                   "ascending": order == "asc", "meters": meters}
                    }
                }}),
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
        Ok(json!({"_geo_distance": geo}))
    }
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
