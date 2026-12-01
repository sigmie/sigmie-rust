use super::{Field, Properties};
use serde_json::{Value, json};
pub(super) fn check(v: &Value) -> Result<(), String> {
    let shards = &v["_shards"];
    let clusters = &v["_clusters"];
    if !v["error"].is_null() || v["status"].as_u64().unwrap_or(200) >= 400 {
        return Err(v["error"].to_string());
    }
    if v["timed_out"] == true
        || shards["failed"].as_u64().unwrap_or(0) > 0
        || shards["successful"]
            .as_u64()
            .zip(shards["total"].as_u64())
            .is_some_and(|(s, t)| s < t)
        || ["partial", "failed"]
            .iter()
            .any(|k| clusters[k].as_u64().unwrap_or(0) > 0)
    {
        return Err("Search returned incomplete results.".into());
    }
    Ok(())
}
pub(super) fn hide_vectors(hit: &mut Value) {
    if let Some(source) = hit.get_mut("_source").and_then(Value::as_object_mut) {
        source.remove("_embeddings");
    }
    for group in hit
        .get_mut("inner_hits")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|m| m.values_mut())
    {
        if let Some(members) = group["hits"]["hits"].as_array_mut() {
            for hit in members {
                hide_vectors(hit);
            }
        }
    }
}
pub(super) fn facets(
    properties: &Properties,
    fields: &[String],
    raw: &Value,
    aliases: &std::collections::BTreeMap<String, String>,
) -> Result<Value, String> {
    let mut out = json!({});
    for path in fields {
        let Some((field, nesting)) = properties.resolve(path) else {
            continue;
        };
        let mut aggs = &raw[aliases.get(path).unwrap_or(path)];
        if nesting.is_some() {
            while let Some(n) = aggs.get("_nested") {
                aggs = n;
            }
            aggs = &aggs[path];
        }
        out[path] = facet(field, path, aggs, nesting.is_some())?;
    }
    Ok(out)
}
fn facet(field: &Field, path: &str, aggs: &Value, nested: bool) -> Result<Value, String> {
    let count = |b: &Value| {
        if nested {
            b["_documents"]["doc_count"].as_u64()
        } else {
            b["doc_count"].as_u64()
        }
        .unwrap_or(0)
    };
    if field.kind() == "price" {
        let histogram = &aggs[format!("{path}_histogram")];
        let buckets = histogram["buckets"].as_array().cloned().unwrap_or_default();
        let interval = histogram["meta"]["interval"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.);
        let mut out = json!({});
        let mut next: Option<f64> = None;
        for bucket in buckets {
            let lower = bucket["key"]
                .as_f64()
                .ok_or("Missing numeric histogram key.")?;
            if let Some(width) = interval {
                let step = (lower / width).round();
                if let Some(mut i) = next {
                    if step - i >= 100000.
                        || out.as_object().unwrap().len() as f64 + (step - i) > 100000.
                    {
                        return Err("Histogram exceeds 100000 buckets.".into());
                    }
                    // Relative offsets prevent an unrepresentably large lower bound from stalling the loop.
                    for offset in 0..((step - i).max(0.) as usize) {
                        let value = (i + offset as f64) * width;
                        out[value.to_string()] = json!(0);
                    }
                    i = step + 1.;
                    next = Some(i);
                } else {
                    next = Some(step + 1.);
                }
            }
            out[lower.to_string()] = json!(count(&bucket));
            if out.as_object().unwrap().len() > 100000 {
                return Err("Histogram exceeds 100000 buckets.".into());
            }
        }
        return Ok(
            json!({"histogram":out,"min":aggs[format!("{path}_min")]["value"],"max":aggs[format!("{path}_max")]["value"]}),
        );
    }
    if matches!(field.ty(), "date" | "date_nanos") {
        return Ok(
            json!({"count":count(&aggs[format!("{path}_present")]),"min":aggs[path]["min_as_string"],"max":aggs[path]["max_as_string"]}),
        );
    }
    if matches!(field.ty(), "text" | "keyword") {
        let mut counts = json!({});
        for bucket in aggs[path]["buckets"].as_array().into_iter().flatten() {
            if let Some(key) = bucket.get("key") {
                counts[key
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| key.to_string())] = json!(count(bucket));
            }
        }
        return Ok(counts);
    }
    Ok(aggs.get(path).cloned().unwrap_or_else(|| json!([])))
}
