use std::sync::LazyLock;

use regex::bytes::Regex;
use serde::de::Error;
use serde_json::{Value, value::RawValue};

/// Preserve integer tokens outside serde_json's native i64/u64 range as decimal strings.
pub(super) fn decode(bytes: &[u8]) -> serde_json::Result<Value> {
    static CANDIDATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:[0-9]{19}|-0(?:[,}\]\s]|$))").unwrap());
    if !CANDIDATE.is_match(bytes) {
        return parse(bytes);
    }

    static TOKENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*"#).unwrap());
    let mut rewritten = Vec::new();
    let mut copied = 0;
    for token in TOKENS.find_iter(bytes) {
        let literal = token.as_bytes();
        if literal == b"-0" {
            rewritten.extend_from_slice(&bytes[copied..token.start()]);
            rewritten.push(b'0');
        } else if literal.len() >= 19 && literal[0] != b'"' && !literal.iter().any(|b| matches!(b, b'.' | b'e' | b'E'))
        {
            let integer = std::str::from_utf8(literal).expect("numeric tokens contain only ASCII");
            let native_range = i128::from(i64::MIN)..=i128::from(u64::MAX);
            if integer.parse::<i128>().is_ok_and(|value| native_range.contains(&value)) {
                continue;
            }
            rewritten.extend_from_slice(&bytes[copied..token.start()]);
            rewritten.push(b'"');
            rewritten.extend_from_slice(literal);
            rewritten.push(b'"');
        } else {
            continue;
        }
        copied = token.end();
    }
    if copied == 0 {
        return parse(bytes);
    }
    // Quoting a number could turn an invalid object key into valid JSON.
    serde_json::from_slice::<&RawValue>(bytes)?;
    rewritten.extend_from_slice(&bytes[copied..]);
    parse(&rewritten)
}

fn parse(bytes: &[u8]) -> serde_json::Result<Value> {
    let mut value = serde_json::from_slice(bytes)?;
    normalize_decimals(&mut value)?;
    Ok(value)
}

// With arbitrary_precision, serde_json compares decimal spellings and accepts exponents outside f64.
fn normalize_decimals(value: &mut Value) -> serde_json::Result<()> {
    match value {
        Value::Array(values) => values.iter_mut().try_for_each(normalize_decimals),
        Value::Object(object) => object.values_mut().try_for_each(normalize_decimals),
        Value::Number(number) if !number.is_i64() && !number.is_u64() => {
            let float = number
                .as_f64()
                .ok_or_else(|| serde_json::Error::custom("number out of range"))?;
            *value = Value::from(float);
            Ok(())
        }
        _ => Ok(()),
    }
}
