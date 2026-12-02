//! PHP-compatible JSON escaping and numeric formatting.
use std::fmt::Write;

use serde_json::{Map, Number, Value};

/// Project a native engine value into PHP's JSON_BIGINT_AS_STRING representation.
pub(crate) fn stringify_bigints(value: &mut Value) {
    match value {
        Value::Number(number) if is_php_bigint(number) => *value = Value::String(number.to_string()),
        Value::Array(items) => items.iter_mut().for_each(stringify_bigints),
        Value::Object(object) => object.values_mut().for_each(stringify_bigints),
        _ => {}
    }
}

pub(crate) fn encode(value: &Value) -> String {
    let mut encoded = String::new();
    write_json(&mut encoded, value, false);
    encoded
}

pub(crate) fn encode_object(value: &Map<String, Value>) -> String {
    let mut encoded = String::new();
    write_object(&mut encoded, value, false);
    encoded
}

pub(crate) fn encode_prompt(value: &Map<String, Value>) -> String {
    let mut encoded = String::new();
    write_object(&mut encoded, value, true);
    encoded
}

fn write_json(encoded: &mut String, value: &Value, bigint_as_string: bool) {
    match value {
        Value::String(value) => write_string(encoded, value),
        Value::Number(value) if bigint_as_string && is_php_bigint(value) => {
            write!(encoded, "\"{value}\"").expect("writing to a String cannot fail");
        }
        Value::Number(value) => encoded.push_str(&number(value, true)),
        Value::Array(values) => {
            encoded.push('[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    encoded.push(',');
                }
                write_json(encoded, value, bigint_as_string);
            }
            encoded.push(']');
        }
        Value::Object(value) => write_object(encoded, value, bigint_as_string),
        Value::Bool(true) => encoded.push_str("true"),
        Value::Bool(false) => encoded.push_str("false"),
        Value::Null => encoded.push_str("null"),
    }
}

fn write_object(encoded: &mut String, object: &Map<String, Value>, bigint_as_string: bool) {
    encoded.push('{');
    for (index, (key, value)) in object.iter().enumerate() {
        if index > 0 {
            encoded.push(',');
        }
        write_string(encoded, key);
        encoded.push(':');
        write_json(encoded, value, bigint_as_string);
    }
    encoded.push('}');
}

fn write_string(encoded: &mut String, value: &str) {
    encoded.push('"');
    for unit in value.encode_utf16() {
        match unit {
            0x22 => encoded.push_str("\\\""),
            0x5c => encoded.push_str("\\\\"),
            0x2f => encoded.push_str("\\/"),
            0x08 => encoded.push_str("\\b"),
            0x0c => encoded.push_str("\\f"),
            0x0a => encoded.push_str("\\n"),
            0x0d => encoded.push_str("\\r"),
            0x09 => encoded.push_str("\\t"),
            0x20..=0x7f => encoded.push(unit as u8 as char),
            _ => write!(encoded, "\\u{unit:04x}").expect("writing to a String cannot fail"),
        }
    }
    encoded.push('"');
}

pub(crate) fn is_php_bigint(value: &Number) -> bool {
    if value.is_i64() || value.is_f64() {
        return false;
    }
    value.is_u64() || !value.to_string().contains(['.', 'e', 'E'])
}

pub(crate) fn number(value: &Number, full_precision: bool) -> String {
    if let Some(integer) = value.as_i64() {
        return integer.to_string();
    }
    // A caller using arbitrary_precision can supply exponents beyond the range of a PHP float.
    value
        .as_f64()
        .map_or_else(|| value.to_string(), |float| php_float(float, full_precision))
}

fn php_float(value: f64, full_precision: bool) -> String {
    let decimal = if full_precision {
        // PHP and serde_json round shortest decimal ties to even.
        Value::from(value).to_string()
    } else {
        format!("{value:.13e}")
    };
    let (mantissa, exponent) = decimal
        .split_once('e')
        .map_or((decimal.as_str(), 0), |(mantissa, exponent)| {
            let exponent = exponent.parse::<i32>().expect("finite float has an integer exponent");
            (mantissa, exponent)
        });
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let unsigned = mantissa.trim_start_matches('-');
    let point = unsigned.find('.').unwrap_or(unsigned.len()) as i32;
    let digits = unsigned.replace('.', "");
    let significant = digits.trim_start_matches('0');
    let point = point + exponent - (digits.len() - significant.len()) as i32;
    let digits = significant.trim_end_matches('0');
    if digits.is_empty() {
        return format!("{sign}0");
    }

    let exponent = point - 1;
    let last_fixed = if full_precision { 16 } else { 13 };
    if !(-4..=last_fixed).contains(&exponent) {
        let mark = if full_precision { 'e' } else { 'E' };
        let fraction = if digits.len() == 1 { "0" } else { &digits[1..] };
        return format!("{sign}{}.{fraction}{mark}{exponent:+}", &digits[..1]);
    }

    if point <= 0 {
        return format!("{sign}0.{}{digits}", "0".repeat((-point) as usize));
    }
    let split = point as usize;
    if split >= digits.len() {
        return format!("{sign}{digits}{}", "0".repeat(split - digits.len()));
    }
    format!("{sign}{}.{}", &digits[..split], &digits[split..])
}
