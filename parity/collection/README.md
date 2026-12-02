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

Register a `CollectionHook` with `Sigmie::add_collection_hook`, `Client::with_collection_hook`, or `Collection::with_hook`. Hooks process documents after embedding and before the bulk write. The after callback receives confirmed document IDs. An error in that callback returns the confirmed writes in `Error::BulkInterrupted`.

The async callbacks can await a provider or write to a second index through `HookContext::client`. That client shares the connection and starts collections with hooks cleared, so a sidecar write cannot reenter the same hook. Named-index rebuilds retain the write configuration and pass the public alias to callbacks. The [rebuild and sidecar test](../../tests/collection_wire.rs) exercises start, resume, and write through the public APIs.

The [collection validation producer](validation.php) runs the upstream document processor and records JSON inputs, mapping definitions, and validation messages. See [PHP capture and replay](../README.md) for the reference checkout. The Rust suite replays the cases through both the public validator and collection. The live tests use a deterministic embedding provider and disposable, uniquely named indices. Each run deletes the exact indices it creates.

```bash
php parity/collection/validation.php ../sigmie | cmp - parity/collection/validation.json
cargo test --offline --test collection_wire
SIGMIE_TEST_ELASTICSEARCH="$elasticsearch_endpoint" \
SIGMIE_TEST_OPENSEARCH="$opensearch_endpoint" \
cargo test --offline --test collection -- --include-ignored
```

## In-memory collections

Use `sigmie::collection::Collection` to group, deduplicate, and reshape source rows. A group retains row order. A null category groups under the empty key, and a missing category skips the row.

```rust
use serde_json::json;
use sigmie::collection::Collection;

let rows: Collection<_> = [
    json!({"title": "Alpha Guide", "category": "public"}),
    json!({"title": "Beta Guide", "category": null}),
    json!({"title": "Untitled"}),
].into_iter().collect();

let grouped = rows.group_by("category")?;
assert_eq!(grouped.get("public").unwrap()[0]["title"], "Alpha Guide");
assert_eq!(grouped.get("").unwrap()[0]["title"], "Beta Guide");
```

Construct a collection with `from_entries` when sparse or named key order matters. JSON objects follow serde_json key ordering. Use `push`, `insert`, `remove`, and `iter` for direct access. Rust represents callbacks with typed pairs, depth with integer levels, and row properties with JSON fields. Native PHP date objects remain outside the JSON source model.

The [in-memory case map](memory.tsv) links the PHP tests to `cargo test --offline --test collection_memory`.

Collection reads page through an engine snapshot. `with_page_size` controls the number of hits requested for `all` and `take`. Partial bulk failures carry ordered item results, including the IDs and physical indices of successful writes.

`Field::date_for_write` converts a typed timestamp using its mapped format. For 250 milliseconds before the Unix epoch, PHP and Rust emit `"-0.250000"` for `epoch_second` and `-250` for `epoch_millis`. Elasticsearch 9.1.3 accepts both. OpenSearch 3.2.0 rejects the negative fractional second with HTTP 400 and accepts the millisecond value.

The memory suite also tests numeric-key reindexing in `merge` and key preservation in `merge_named`.
