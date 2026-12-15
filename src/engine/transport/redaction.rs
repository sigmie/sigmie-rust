use std::{borrow::Cow, cmp::Reverse, sync::LazyLock};

use base64::Engine as _;
use regex::{Captures, Regex};
use reqwest::{Request, header::AUTHORIZATION};
use serde_json::{Value, value::RawValue};

static JSON_STRING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*""#).expect("JSON string pattern"));

pub(in super::super) struct SigningRedactions(Vec<String>);

impl SigningRedactions {
    pub(super) fn new(original: &Request, signed: &mut Request) -> Self {
        let mut secrets = Vec::new();
        let mut mark = |value: &str| {
            if !value.is_empty() {
                secrets.push(value.to_owned());
            }
        };
        for (name, value) in signed.headers_mut() {
            let credential_header = matches!(
                name.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "x-api-key" | "x-amz-security-token"
            );
            if !credential_header && !value.is_sensitive() {
                continue;
            }
            value.set_sensitive(true);
            if let Ok(value) = value.to_str() {
                mark(value);
                if name == AUTHORIZATION
                    && let Some((scheme, credentials)) = value.split_once(' ')
                {
                    mark(credentials);
                    if scheme.eq_ignore_ascii_case("basic") {
                        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(credentials)
                            && let Ok(pair) = std::str::from_utf8(&decoded)
                            && let Some((_, password)) = pair.split_once(':')
                        {
                            mark(password);
                        }
                    } else if scheme.starts_with("AWS4-") {
                        for attribute in credentials.split(',').map(str::trim) {
                            if let Some(credential) = attribute.strip_prefix("Credential=") {
                                mark(credential);
                                mark(credential.split('/').next().unwrap_or_default());
                            } else if let Some(signature) = attribute.strip_prefix("Signature=") {
                                mark(signature);
                            }
                        }
                    }
                }
            }
        }
        let original_pairs: Vec<_> = original.url().query_pairs().collect();
        for (name, value) in signed.url().query_pairs() {
            if !original_pairs.iter().any(|pair| pair.0 == name && pair.1 == value) && is_credential_query_param(&name)
            {
                mark(&value);
                if name.eq_ignore_ascii_case("x-amz-credential") {
                    mark(value.split('/').next().unwrap_or_default());
                }
            }
        }
        let original_query: Vec<_> = original.url().query().unwrap_or_default().split('&').collect();
        for pair in signed.url().query().unwrap_or_default().split('&') {
            if !original_query.contains(&pair)
                && let Some((name, value)) = pair.split_once('=')
                && is_credential_query_param(name)
            {
                mark(value);
            }
        }
        secrets.sort_unstable_by(|a, b| (Reverse(a.len()), a).cmp(&(Reverse(b.len()), b)));
        secrets.dedup();
        Self(secrets)
    }

    pub(super) fn response_body(&self, bytes: &[u8]) -> String {
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        if self.0.is_empty() {
            return text;
        }
        if serde_json::from_str::<&RawValue>(&text).is_ok() {
            // Rewrite only strings so response numbers and formatting retain their exact representation.
            return JSON_STRING
                .replace_all(&text, |captures: &Captures<'_>| {
                    let raw = &text[captures.get(0).expect("JSON string match").range()];
                    let Ok(mut value) = serde_json::from_str::<String>(raw) else {
                        return Cow::Borrowed(raw);
                    };
                    if !self.text(&mut value) {
                        return Cow::Borrowed(raw);
                    }
                    Cow::Owned(serde_json::to_string(&value).expect("serialize JSON string"))
                })
                .into_owned();
        }
        self.text(&mut text);
        text
    }

    pub(in super::super) fn apply(&self, value: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        match value {
            Value::String(text) => {
                self.text(text);
            }
            Value::Array(values) => values.iter_mut().for_each(|value| self.apply(value)),
            Value::Object(object) => {
                for value in object.values_mut() {
                    self.apply(value);
                }
                if object
                    .keys()
                    .any(|key| self.0.iter().any(|secret| key.contains(secret)))
                {
                    *object = std::mem::take(object)
                        .into_iter()
                        .map(|(mut key, value)| {
                            self.text(&mut key);
                            (key, value)
                        })
                        .collect();
                }
            }
            _ => {}
        }
    }

    pub(in super::super) fn text(&self, text: &mut String) -> bool {
        let mut changed = false;
        for secret in &self.0 {
            if text.contains(secret) {
                *text = text.replace(secret, "[redacted]");
                changed = true;
            }
        }
        changed
    }
}

fn is_credential_query_param(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "x-amz-algorithm" | "x-amz-date" | "x-amz-expires" | "x-amz-signedheaders"
    ) {
        return false;
    }
    [
        "token", "secret", "sig", "key", "auth", "cred", "pass", "jwt", "bearer", "cookie",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}
