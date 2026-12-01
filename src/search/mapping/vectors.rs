use crate::{
    engine::Engine,
    semantic::{Similarity, VectorField},
};
use serde_json::{Value, json};

pub(super) fn similarity(mapping: &Value) -> Similarity {
    let metric = mapping["similarity"]
        .as_str()
        .or(mapping["method"]["space_type"].as_str())
        .or(mapping["space_type"].as_str());
    match metric {
        Some("l2_norm" | "l2" | "hamming") => Similarity::Euclidean,
        Some("dot_product" | "innerproduct") => Similarity::DotProduct,
        Some("max_inner_product") => Similarity::MaxInnerProduct,
        None if mapping["type"] == "knn_vector" || mapping["element_type"] == "bit" => {
            Similarity::Euclidean
        }
        _ => Similarity::Cosine,
    }
}

pub(super) fn restore_definition(raw: &Value) -> Result<VectorField, String> {
    let number = |name| {
        raw[name]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
    };
    let string = |name| raw[name].as_str().map(str::to_owned);
    let dimensions = number("dimensions")
        .filter(|&value| value != 0)
        .ok_or("Semantic vector dimensions must be positive.")?;
    let mut vector = if raw["accuracy"].is_null() {
        let mut vector = VectorField::default();
        vector.dimensions = dimensions;
        vector
    } else {
        let accuracy = number("accuracy")
            .and_then(|value| u8::try_from(value).ok())
            .ok_or("Invalid semantic vector accuracy.")?;
        VectorField::accuracy(accuracy, dimensions).map_err(|error| error.to_string())?
    };
    if let Some(kind) = raw["index_type"].as_str() {
        vector.index_type(kind).map_err(|error| error.to_string())?;
    }
    if let Some(metric) = raw["similarity"].as_str() {
        vector.similarity = Some(match metric {
            "cosine" => Similarity::Cosine,
            "l2_norm" => Similarity::Euclidean,
            "dot_product" => Similarity::DotProduct,
            "max_inner_product" => Similarity::MaxInnerProduct,
            _ => return Err(format!("Unknown semantic vector similarity {metric}.")),
        });
    }
    vector.m = number("m");
    vector.ef_construction = number("ef_construction");
    vector.api = string("api");
    vector.search_api = string("search_api");
    vector.boosted_by = string("boosted_by");
    vector.normalize = raw["normalize"].as_bool().unwrap_or(true);
    Ok(vector)
}

pub(super) fn convert(mut mapping: Value, engine: Engine) -> Value {
    let native = match (engine, mapping["type"].as_str()) {
        (Engine::Elasticsearch, Some("knn_vector")) => elasticsearch(&mapping),
        (Engine::OpenSearch, Some("dense_vector")) => opensearch(&mapping),
        _ => return mapping,
    };
    if let Some(meta) = mapping.as_object_mut().and_then(|map| map.remove("meta")) {
        let mut native = native;
        native["meta"] = meta;
        return native;
    }
    native
}

fn elasticsearch(knn: &Value) -> Value {
    let metric = match similarity(knn) {
        Similarity::DotProduct => Similarity::MaxInnerProduct,
        other => other,
    };
    let mut dense = json!({
        "type":"dense_vector", "dims":knn["dimension"].as_u64().unwrap_or(384), "index":true,
        "similarity":metric.elasticsearch_name()
    });
    if let Some(kind) = knn["data_type"].as_str() {
        dense["element_type"] = json!(match kind.to_ascii_lowercase().as_str() {
            "binary" => "bit".into(),
            other => other.to_owned(),
        });
    }
    if knn["method"].is_object() {
        let mut options = json!({"type":knn["method"]["name"].as_str().unwrap_or("hnsw")});
        for key in ["m", "ef_construction"] {
            if let Some(value) = knn["method"]["parameters"].get(key) {
                options[key] = value.clone();
            }
        }
        dense["index_options"] = options;
    }
    dense
}

fn opensearch(dense: &Value) -> Value {
    let mut knn = json!({"type":"knn_vector","dimension":dense["dims"]});
    if let Some(kind) = dense["element_type"].as_str() {
        knn["data_type"] = json!(if kind == "bit" { "binary" } else { kind });
    }
    if dense["index"] != false {
        let metric = match similarity(dense) {
            Similarity::Cosine => "cosinesimil",
            Similarity::Euclidean => "l2",
            Similarity::DotProduct | Similarity::MaxInnerProduct => "innerproduct",
        };
        let mut method = json!({"name":"hnsw","engine":"lucene","space_type":metric});
        for key in ["m", "ef_construction"] {
            if let Some(value) = dense["index_options"].get(key) {
                method["parameters"][key] = value.clone();
            }
        }
        knn["method"] = method;
    }
    knn
}
