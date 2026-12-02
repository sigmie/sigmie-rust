use serde_json::Value;

pub(crate) fn diff(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    diff_with(expected, actual, path, &|_, _, _| false)
}

pub(crate) fn diff_with(
    expected: &Value,
    actual: &Value,
    path: &str,
    equivalent: &impl Fn(&str, &Value, &Value) -> bool,
) -> Option<String> {
    if expected == actual || equivalent(path, expected, actual) {
        return None;
    }
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            for (key, expected) in expected {
                let key_path = pointer_key(path, key);
                let Some(actual) = actual.get(key) else {
                    return Some(format!("${key_path}: expected {expected}, got missing key"));
                };
                if let Some(error) = diff_with(expected, actual, &key_path, equivalent) {
                    return Some(error);
                }
            }
            actual
                .iter()
                .find(|(key, _)| !expected.contains_key(*key))
                .map(|(key, actual)| {
                    let key_path = pointer_key(path, key);
                    format!("${key_path}: expected missing key, got {actual}")
                })
        }
        (Value::Array(expected), Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return Some(format!(
                    "${path}: expected {} items, got {}",
                    expected.len(),
                    actual.len()
                ));
            }
            expected
                .iter()
                .zip(actual)
                .enumerate()
                .find_map(|(i, (expected, actual))| diff_with(expected, actual, &format!("{path}/{i}"), equivalent))
        }
        _ => Some(format!("${path}: expected {expected}, got {actual}")),
    }
}

pub(crate) fn pointer_key(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}

// PHP's json_encode emits a whole-valued float as an integer without
// JSON_PRESERVE_ZERO_FRACTION. Convert the float to a wider integer so the
// integer side retains all of its bits, including above f64's exact range.
pub(crate) fn php_integral_float(expected: &Value, actual: &Value) -> bool {
    if !actual.is_f64() {
        return false;
    }
    let float = actual.as_f64().unwrap();
    float.fract() == 0.0
        && expected
            .as_i64()
            .map(i128::from)
            .or_else(|| expected.as_u64().map(i128::from))
            == Some(float as i128)
}
