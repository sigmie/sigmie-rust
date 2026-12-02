//! Ordered in-memory collections for values and search results.

use std::{collections::HashMap, fmt};

use serde_json::Value;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Key(KeyKind);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum KeyKind {
    Index(i64),
    Name(String),
}

impl Key {
    pub fn as_index(&self) -> Option<i64> {
        match self.0 {
            KeyKind::Index(index) => Some(index),
            KeyKind::Name(_) => None,
        }
    }

    /// Convert a JSON scalar to a grouping key. Null groups under an empty
    /// name, booleans under 0 or 1, and decimal values keep their precision.
    pub fn from_group_value(value: &Value) -> Result<Self, InvalidGroupKey> {
        match value {
            Value::Null => Ok(Self::from("")),
            Value::Bool(value) => Ok(Self::from(i64::from(*value))),
            Value::String(value) => Ok(Self::from(value.as_str())),
            Value::Number(number) => {
                if let Some(index) = number.as_i64() {
                    return Ok(Self::from(index));
                }
                let Some(float) = number.as_f64().filter(|_| number.is_f64()) else {
                    return Ok(Self::from(number.to_string()));
                };
                if float == 0.0 {
                    return Ok(Self::from(0));
                }
                if (1e-4..1e17).contains(&float.abs()) {
                    return Ok(Self::from(float.to_string()));
                }
                let exponent = format!("{float:e}");
                let (mantissa, power) = exponent.split_once('e').expect("scientific notation");
                let decimal = if mantissa.contains('.') { "" } else { ".0" };
                let sign = if power.starts_with('-') { "" } else { "+" };
                Ok(Self::from(format!("{mantissa}{decimal}e{sign}{power}")))
            }
            Value::Array(_) | Value::Object(_) => Err(InvalidGroupKey),
        }
    }

    /// Coerce a string, bool, or numeric offset within the signed key range.
    /// Append on a null offset with [Collection::push].
    pub fn from_offset(value: &Value) -> Option<Self> {
        match value {
            Value::String(value) => Some(Self::from(value.as_str())),
            Value::Bool(value) => Some(Self::from(i64::from(*value))),
            Value::Number(number) => {
                if let Some(index) = number.as_i64() {
                    return Some(Self::from(index));
                }
                let index = number.as_f64()?;
                (index >= i64::MIN as f64 && index < -(i64::MIN as f64)).then(|| Self::from(index as i64))
            }
            _ => None,
        }
    }
}

impl From<i64> for Key {
    fn from(index: i64) -> Self {
        Self(KeyKind::Index(index))
    }
}

impl From<String> for Key {
    fn from(name: String) -> Self {
        if let Ok(index) = name.parse::<i64>()
            && index.to_string() == name
        {
            return Self::from(index);
        }
        Self(KeyKind::Name(name))
    }
}

impl From<&str> for Key {
    fn from(name: &str) -> Self {
        Self::from(name.to_owned())
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            KeyKind::Index(index) => index.fmt(formatter),
            KeyKind::Name(name) => name.fmt(formatter),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidGroupKey;

impl fmt::Display for InvalidGroupKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("group keys must be scalar JSON values")
    }
}

impl std::error::Error for InvalidGroupKey {}

#[derive(Clone, Debug)]
pub struct Collection<T> {
    entries: Vec<(Key, T)>,
    positions: HashMap<Key, usize>,
    next_index: Option<i64>,
}

impl<T: PartialEq> PartialEq for Collection<T> {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl<T> Default for Collection<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Collection<T> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            positions: HashMap::new(),
            next_index: None,
        }
    }

    pub fn from_entries<K: Into<Key>>(entries: impl IntoIterator<Item = (K, T)>) -> Self {
        let mut collection = Self::new();
        for (key, value) in entries {
            collection.insert(key, value);
        }
        collection
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn first(&self) -> Option<&T> {
        self.entries.first().map(|(_, value)| value)
    }

    pub fn last(&self) -> Option<&T> {
        self.entries.last().map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&Key, &T)> + ExactSizeIterator {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = &Key> {
        self.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl ExactSizeIterator<Item = &T> {
        self.iter().map(|(_, value)| value)
    }

    pub fn into_entries(self) -> Vec<(Key, T)> {
        self.entries
    }

    pub fn contains_key(&self, key: impl Into<Key>) -> bool {
        self.positions.contains_key(&key.into())
    }

    pub fn get(&self, key: impl Into<Key>) -> Option<&T> {
        self.positions
            .get(&key.into())
            .map(|&position| &self.entries[position].1)
    }

    pub fn index_of(&self, value: &T) -> Option<&Key>
    where
        T: PartialEq,
    {
        self.iter().find_map(|(key, entry)| (entry == value).then_some(key))
    }

    pub fn insert(&mut self, key: impl Into<Key>, value: T) -> Option<T> {
        let key = key.into();
        if let Some(&position) = self.positions.get(&key) {
            return Some(std::mem::replace(&mut self.entries[position].1, value));
        }
        if let Some(index) = key.as_index()
            && self.next_index.is_none_or(|next| index >= next)
        {
            self.next_index = Some(index.saturating_add(1));
        }
        self.positions.insert(key.clone(), self.entries.len());
        self.entries.push((key, value));
        None
    }

    /// Append at the next numeric key, including after a removed high key.
    /// Returns the original value if no larger integer key is available.
    pub fn push(&mut self, value: T) -> Result<i64, T> {
        let index = self.next_index.unwrap_or(0);
        if index == i64::MAX && self.contains_key(index) {
            return Err(value);
        }
        self.insert(index, value);
        Ok(index)
    }

    pub fn remove(&mut self, key: impl Into<Key>) -> Option<T> {
        let position = self.positions.remove(&key.into())?;
        let (_, removed) = self.entries.remove(position);
        for (position, (key, _)) in self.entries.iter().enumerate().skip(position) {
            *self.positions.get_mut(key).expect("an entry has a position") = position;
        }
        Some(removed)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.positions.clear();
        self.next_index = None;
    }

    /// Merge entries, reindexing all numeric keys.
    pub fn merge(self, other: Self) -> Self {
        let mut result = Self::new();
        result.extend_reindexed(self.into_iter().chain(other));
        result
    }

    fn extend_reindexed(&mut self, entries: impl IntoIterator<Item = (Key, T)>) {
        for (key, value) in entries {
            if key.as_index().is_some() {
                let index = self.next_index.unwrap_or(0);
                self.insert(index, value);
            } else {
                self.insert(key, value);
            }
        }
    }

    /// Merge entries by key, including numeric keys.
    pub fn merge_named(mut self, other: Self) -> Self {
        for (key, value) in other {
            self.insert(key, value);
        }
        self
    }

    pub fn map<U>(&self, mut map: impl FnMut(&T, &Key) -> U) -> Collection<U> {
        self.iter().map(|(key, value)| map(value, key)).collect()
    }

    pub fn filter(&self, mut keep: impl FnMut(&T, &Key) -> bool) -> Self
    where
        T: Clone,
    {
        Self::from_entries(
            self.iter()
                .filter(|(key, value)| keep(value, key))
                .map(|(key, value)| (key.clone(), value.clone())),
        )
    }

    pub fn map_with_keys<K: Into<Key>, U, I: IntoIterator<Item = (K, U)>>(
        &self,
        mut map: impl FnMut(&T, &Key) -> I,
    ) -> Collection<U> {
        Collection::from_entries(self.iter().flat_map(|(key, value)| map(value, key)))
    }

    pub fn map_to_dictionary<K: Into<Key>, U>(&self, mut map: impl FnMut(&T, &Key) -> (K, U)) -> Collection<U> {
        Collection::from_entries(self.iter().map(|(key, value)| map(value, key)))
    }

    pub fn map_to_group<K: Into<Key>, U>(&self, mut map: impl FnMut(&T, &Key) -> Option<(K, U)>) -> Collection<Vec<U>> {
        let mut groups = Collection::new();
        for (key, value) in self.iter().filter_map(|(key, value)| map(value, key)) {
            groups.add_to_group(key.into(), value);
        }
        groups
    }
}

impl<T> FromIterator<T> for Collection<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        Self::from_entries((0i64..).zip(values))
    }
}

impl<T> IntoIterator for Collection<T> {
    type Item = (Key, T);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<T> Collection<Vec<T>> {
    fn add_to_group(&mut self, key: Key, value: T) {
        if let Some(&position) = self.positions.get(&key) {
            self.entries[position].1.push(value);
        } else {
            self.insert(key, vec![value]);
        }
    }
}

impl<T: Into<Value>> Collection<T> {
    pub fn into_json_values(self) -> Collection<Value> {
        Collection::from_entries(self.into_iter().map(|(key, value)| (key, value.into())))
    }

    pub fn to_json(&self) -> String
    where
        T: Clone,
    {
        self.clone().into_json().to_string()
    }

    /// Dense, ordered numeric keys become a JSON array. Sparse or named keys
    /// become an object, with their original keys available through [Self::keys].
    pub fn into_json(self) -> Value {
        if self
            .keys()
            .enumerate()
            .all(|(index, key)| key.as_index() == i64::try_from(index).ok())
        {
            Value::Array(self.into_iter().map(|(_, value)| value.into()).collect())
        } else {
            Value::Object(
                self.into_iter()
                    .map(|(key, value)| (key.to_string(), value.into()))
                    .collect(),
            )
        }
    }
}

impl Collection<Value> {
    /// Convert a JSON array or object. JSON object keys follow serde_json's
    /// ordering. Pass ordered pairs to [Self::from_entries] to retain key order.
    pub fn from_json(value: Value) -> Result<Self, Value> {
        match value {
            Value::Array(values) => Ok(values.into_iter().collect()),
            Value::Object(entries) => Ok(Self::from_entries(entries)),
            value => Err(value),
        }
    }

    pub fn flat_map(&self, mut map: impl FnMut(&Value, &Key) -> Value) -> Self {
        let mut result = Self::new();
        for (key, value) in self.iter() {
            match Self::from_json(map(value, key)) {
                Ok(entries) => result.extend_reindexed(entries),
                Err(value) => {
                    result.push(value).expect("a reindexed collection fits in i64");
                }
            }
        }
        result
    }

    /// Remove one layer per level, discarding keys. Use `None` for every layer.
    pub fn flatten(self, depth: Option<usize>) -> Self {
        fn append(value: Value, depth: Option<usize>, output: &mut Vec<Value>) {
            if depth == Some(0) {
                output.push(value);
                return;
            }
            match Collection::from_json(value) {
                Ok(children) => {
                    for (_, child) in children {
                        append(child, depth.map(|depth| depth - 1), output);
                    }
                }
                Err(value) => output.push(value),
            }
        }

        let mut values = Vec::new();
        for (_, value) in self {
            append(value, depth, &mut values);
        }
        values.into_iter().collect()
    }

    /// Remove one layer per level and retain child keys. Later entries replace
    /// earlier entries with the same key.
    pub fn flatten_with_keys(self, depth: usize) -> Self {
        fn append(output: &mut Collection<Value>, entries: Collection<Value>, depth: usize) {
            for (key, value) in entries {
                if depth == 0 {
                    output.insert(key, value);
                    continue;
                }
                match Collection::from_json(value) {
                    Ok(children) => append(output, children, depth - 1),
                    Err(value) => {
                        output.insert(key, value);
                    }
                }
            }
        }

        let mut result = Self::new();
        append(&mut result, self, depth);
        result
    }

    /// Wrap entries in single-key arrays or objects. Use `None` for every layer.
    pub fn deepen(self, depth: Option<usize>) -> Self {
        if depth == Some(0) {
            return self;
        }
        self.into_iter()
            .map(|(key, value)| {
                let value = if depth == Some(1) {
                    value
                } else {
                    match Self::from_json(value) {
                        Ok(children) => children.deepen(depth.map(|depth| depth - 1)).into_json(),
                        Err(value) => value,
                    }
                };
                Self::from_entries([(key, value)]).into_json()
            })
            .collect()
    }

    /// Keep the first occurrence of each scalar using PHP's default string representation.
    pub fn unique(&self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.filter(|value, _| {
            let text = match value {
                Value::Null | Value::Bool(false) => String::new(),
                Value::Bool(true) => String::from("1"),
                Value::String(value) => value.clone(),
                Value::Number(number) => number
                    .as_f64()
                    .filter(|_| number.is_f64())
                    .map_or_else(|| number.to_string(), php_float_string),
                Value::Array(_) | Value::Object(_) => return true,
            };
            seen.insert(text)
        })
    }

    /// Keep the first row for each distinct field value. Missing fields are skipped.
    pub fn unique_by(&self, field: &str) -> Self {
        // Structural JSON equality has no hash. Many distinct field values
        // make this quadratic; a hash index would need to normalize JSON numbers.
        let mut seen = Vec::new();
        self.values()
            .filter(|value| {
                let Some(value) = row_field(value, field) else {
                    return false;
                };
                if seen.contains(&value) {
                    return false;
                }
                seen.push(value);
                true
            })
            .cloned()
            .collect()
    }

    pub fn group_by(&self, field: &str) -> Result<Collection<Vec<Value>>, InvalidGroupKey> {
        let mut groups = Collection::new();
        for row in self.values() {
            if let Some(value) = row_field(row, field) {
                groups.add_to_group(Key::from_group_value(value)?, row.clone());
            }
        }
        Ok(groups)
    }
}

fn php_float_string(value: f64) -> String {
    // PHP's default precision is 14 significant digits with scientific notation below 1e-4 or at 1e14.
    let scientific = format!("{value:.13e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("f64 scientific notation");
    let exponent: i32 = exponent.parse().expect("f64 scientific exponent");
    if (-4..14).contains(&exponent) {
        let precision = (13 - exponent) as usize;
        let fixed = format!("{value:.precision$}");
        return match fixed.split_once('.') {
            Some(_) => fixed.trim_end_matches('0').trim_end_matches('.').to_owned(),
            None => fixed,
        };
    }

    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    let decimal = if mantissa.contains('.') { "" } else { ".0" };
    format!("{mantissa}{decimal}E{exponent:+}")
}

fn row_field<'a>(value: &'a Value, field: &str) -> Option<&'a Value> {
    match value {
        Value::Array(items) => usize::try_from(Key::from(field).as_index()?)
            .ok()
            .and_then(|index| items.get(index)),
        _ => value.get(field),
    }
}
