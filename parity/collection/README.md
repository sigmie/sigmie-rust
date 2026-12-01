# Collection writes

Attach a field schema, semantic field definitions, and named embedding providers to the collection. Declare combos in dependency order. A combo with no vectors still produces its text field.

```rust
let documents = client.collection("people")
    .with_properties(properties)
    .with_semantic_fields(fields)
    .with_embedding_provider("default", provider);

documents.merge(&[Document::new(json!({"first": "Augusta"})).with_id("1")]).await?;
```

All input documents in a merge pass schema validation before the first provider call or engine write. The writer reads the complete source when a combo, boost, range, or geo point needs stored values. It writes through the original target and checks the physical index, sequence number, and primary term. A conflict returns the engine's bulk item. Inserts for known missing IDs use `create`. A missing index on a collection that allows automatic index creation uses ordinary upsert.

The PHP oracle in `validation.php` runs the upstream document processor and records JSON inputs, mapping definitions and validation messages. The Rust suite replays the cases through both the public validator and collection. The live tests use a deterministic embedding provider and disposable, uniquely named indices. Each run deletes the exact indices it creates.

```bash
php parity/collection/validation.php ../sigmie | cmp - parity/collection/validation.json
cargo test --offline --test collection_wire
SIGMIE_TEST_ELASTICSEARCH="$elasticsearch_endpoint" \
SIGMIE_TEST_OPENSEARCH="$opensearch_endpoint" \
cargo test --offline --test collection -- --include-ignored
```

Rust accepts JSON source documents. PHP's in-memory collection grouping, native date objects, sparse PHP arrays, and PHP array access are separate APIs. Collection hooks are outside this write-path implementation.
