use super::{IndexTool, IndexTools};
use crate::{
    analytics::{AnalyticsRequest, QueryRecipe},
    engine::Error,
};
use serde_json::{Value, json};
use std::sync::LazyLock;

static METADATA: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("analytics-metadata.json"))
        .expect("analytics schema and examples")
});

impl IndexTools<'_> {
    pub(super) fn analytics_properties(&self) -> Value {
        METADATA["properties"].clone()
    }

    pub(super) fn analytics_description(&self) -> String {
        let props = self.index.properties();
        let fields = props.fields();
        let available = |kind: &str| {
            fields
                .iter()
                .filter(|(p, f)| {
                    !self.is_private(p)
                        && props.resolve(p).is_some_and(|(_, nested)| nested.is_none())
                        && match kind {
                            "date" => matches!(f.ty(), "date" | "date_nanos"),
                            "numeric" => matches!(
                                f.ty(),
                                "integer"
                                    | "long"
                                    | "byte"
                                    | "short"
                                    | "unsigned_long"
                                    | "float"
                                    | "half_float"
                                    | "double"
                                    | "scaled_float"
                            ),
                            "keyword" => {
                                f.ty() == "keyword"
                                    || f.ty() == "text" && f.keyword_subfield().is_some()
                            }
                            "geo" => f.ty() == "geo_point",
                            _ => false,
                        }
                })
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>()
        };
        let dates = available("date");
        let nums = available("numeric");
        let keys = available("keyword");
        let geo = available("geo");
        let private = self
            .private_fields
            .iter()
            .filter(|p| p.as_str() != "_embeddings")
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let note = if private.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nPrivate fields (filter only; never listed, grouped, faceted or sorted): {private}."
            )
        };
        let show = |names: &[&str], empty: &str| {
            if names.is_empty() {
                empty.into()
            } else {
                names.join(", ")
            }
        };
        let names = [
            (
                "describe_index_index_placeholder",
                self.name(IndexTool::Describe),
            ),
            ("index_placeholder", self.index.name().into()),
            (
                "{timeline_fields}",
                show(&dates, "(none — this index has no date field)"),
            ),
            ("{numeric_fields}", show(&nums, "(none)")),
            ("{keyword_fields}", show(&keys, "(none)")),
            (
                "{geo_fields}",
                show(&geo, "(none — this index has no geo_point field)"),
            ),
            ("{private_note}", note),
        ];
        let mut description = replace_tokens(METADATA["guide"].as_str().unwrap(), &names);
        description.push_str("\n\nExamples (`widget` → arguments):");
        let fields = [
            (
                "date_placeholder",
                dates.first().copied().unwrap_or("<date_field>").into(),
            ),
            (
                "number_placeholder",
                nums.first().copied().unwrap_or("<numeric_field>").into(),
            ),
            (
                "group_placeholder",
                keys.first().copied().unwrap_or("<keyword_field>").into(),
            ),
            (
                "second_placeholder",
                keys.get(1)
                    .copied()
                    .unwrap_or("<second_keyword_field>")
                    .into(),
            ),
            (
                "geo_placeholder",
                geo.first().copied().unwrap_or("<geo_point_field>").into(),
            ),
        ];
        for example in METADATA["examples"].as_array().unwrap() {
            let mut args = example[1].clone();
            for (key, value) in args.as_object_mut().unwrap() {
                if let Some(s) = value.as_str() {
                    if matches!(key.as_str(), "metrics" | "steps") {
                        let mut nested: Vec<Value> = serde_json::from_str(s).unwrap();
                        for item in &mut nested {
                            for v in item.as_object_mut().unwrap().values_mut() {
                                if let Some(s) = v.as_str() {
                                    *v = json!(replace_tokens(s, &fields));
                                }
                            }
                        }
                        *value = json!(serde_json::to_string(&nested).unwrap());
                    } else {
                        *value = json!(replace_tokens(s, &fields));
                    }
                }
            }
            description.push_str(&format!("\n- {}: {args}", example[0].as_str().unwrap()));
        }
        description
    }

    /// Bind saved slots, validate their index contract and execute under the same field policy as the tool.
    pub async fn run_recipe(
        &self,
        recipe: &QueryRecipe,
        bindings: &serde_json::Map<String, Value>,
    ) -> Result<Value, Error> {
        recipe
            .validate_against(self.index.properties())
            .map_err(Error::Validation)?;
        let request = recipe.bind(bindings).map_err(Error::Validation)?;
        self.run_analytics(&request).await
    }
    pub(super) async fn analytics_result(&self, args: &Value) -> Result<Value, Error> {
        let selected = args
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, v)| AnalyticsRequest::KEYS.contains(&k.as_str()) && !v.is_null())
            .map(|(k, v)| (k.clone(), v.clone()));
        let request =
            AnalyticsRequest::from_array(selected).map_err(|e| Error::Validation(e.to_string()))?;
        self.run_analytics(&request).await
    }
    async fn run_analytics(&self, req: &AnalyticsRequest) -> Result<Value, Error> {
        let args = req.to_array();
        let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or("");
        for key in [
            "date_field",
            "field",
            "bucket_field",
            "group_by",
            "row_field",
            "col_field",
            "cohort_field",
            "id_field",
        ] {
            self.ensure_public(text(key))?;
        }
        for f in text("group_by_fields").split(',') {
            self.ensure_public(f.trim())?;
        }
        if let Ok(metrics) = serde_json::from_str::<Vec<Value>>(text("metrics")) {
            for m in metrics {
                if let Some(f) = m["field"].as_str() {
                    self.ensure_public(f.trim())?;
                }
            }
        }
        for key in ["hit_sort", "sort"] {
            if key == "sort" && text("widget") != "table" {
                continue;
            }
            for token in text(key).split_whitespace() {
                self.ensure_public(token.split([':', '[']).next().unwrap())?;
            }
        }
        let mut result = req
            .execute_scoped(self.index, self.scope.as_ref(), &self.private_fields)
            .await?;
        if let Some(hits) = result
            .pointer_mut("/hits/hits")
            .and_then(Value::as_array_mut)
        {
            for hit in hits {
                if let Some(source) = hit.get_mut("_source") {
                    *source = self.clean_source(source.take(), "");
                }
            }
        }
        let widget = if result.get("result").is_some() {
            &mut result["result"]
        } else {
            &mut result
        };
        if widget["type"] == "table" {
            for row in widget["rows"].as_array_mut().into_iter().flatten() {
                if let Some(doc) = row.get_mut("document") {
                    *doc = self.clean_source(doc.take(), "");
                }
            }
        }
        Ok(result)
    }
}

fn replace_tokens(s: &str, entries: &[(&str, String)]) -> String {
    let mut rest = s;
    let mut out = String::new();
    while let Some((at, key, value)) = entries
        .iter()
        .filter_map(|(key, value)| rest.find(key).map(|pos| (pos, *key, value)))
        .min_by_key(|x| x.0)
    {
        out.push_str(&rest[..at]);
        out.push_str(value);
        rest = &rest[at + key.len()..];
    }
    out.push_str(rest);
    out
}
