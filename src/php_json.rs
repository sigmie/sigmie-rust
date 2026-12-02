//! PHP-compatible JSON integer decoding, escaping and numeric formatting.
use std::{fmt::Write, sync::LazyLock};

use regex::Regex;
use serde_json::{Map, Number, Value, value::RawValue};

/// Keep integer literals outside i64::MIN..=max_integer as exact decimal strings.
pub(crate) fn decode(bytes: &[u8], max_integer: u64) -> serde_json::Result<Value> {
    if !has_special_integer(bytes) {
        return serde_json::from_slice(bytes);
    }

    // Validate before quoting numbers: a bare integer used as an object key is invalid.
    let raw: &RawValue = serde_json::from_slice(bytes)?;
    let text = raw.get();
    // On validated JSON these tokens consume complete strings and numbers, including exponents.
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*"#).unwrap());
    let range = i128::from(i64::MIN)..=i128::from(max_integer);
    let mut quoted = String::new();
    let mut copied = 0;
    for token in TOKENS.find_iter(text) {
        let literal = token.as_str();
        if literal == "-0" {
            quoted.push_str(&text[copied..token.start()]);
            quoted.push('0');
        } else if literal.len() < 19
            || literal.starts_with('"')
            || literal.contains(['.', 'e', 'E'])
            || literal.parse::<i128>().is_ok_and(|integer| range.contains(&integer))
        {
            continue;
        } else {
            quoted.push_str(&text[copied..token.start()]);
            quoted.push('"');
            quoted.push_str(literal);
            quoted.push('"');
        }
        copied = token.end();
    }
    if copied == 0 {
        return serde_json::from_str(text);
    }
    quoted.push_str(&text[copied..]);
    serde_json::from_str(&quoted)
}

pub(crate) fn has_special_integer(bytes: &[u8]) -> bool {
    static CANDIDATE: LazyLock<regex::bytes::Regex> =
        LazyLock::new(|| regex::bytes::Regex::new(r"(?-u:[0-9]{19}|-0(?:[,}\]\s]|$))").unwrap());
    CANDIDATE.is_match(bytes)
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
        Value::Number(value) if bigint_as_string && value.is_u64() && !value.is_i64() => {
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

pub(crate) fn number(value: &Number, full_precision: bool) -> String {
    value.as_i64().map_or_else(
        || php_float(value.as_f64().expect("JSON numbers are finite"), full_precision),
        |integer| integer.to_string(),
    )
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
