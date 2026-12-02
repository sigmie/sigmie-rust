# Engine parity

The Rust client accepts JSON mapping and search bodies. It uses typed operations for bulk writes, document retrieval, and point-in-time scans.

The tests run the Rust client against a loopback HTTP server or disposable engines. See [PHP capture and replay](../README.md) for the reference checkout and the index definition producer.

See [Index lifecycle parity](INDEX-LIFECYCLE.md) for generation creation, updates, rebuilds, and upstream coverage.

## Run

```bash
cargo test --offline --test engine_wire
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9277 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:32778 \
cargo test --offline --test engine_live -- --ignored
```

Set the endpoint variables to disposable instances. The live tests create uniquely named indices and delete those exact indices after each test. The tests ran on Elasticsearch 9.1.3 and OpenSearch 3.2.0.

A connection failure returns to the caller. All clones skip that host for one second, then a later request can use it again. If every host is cooling down, the client returns `NoLiveNodes`. A failed write is never replayed by the node pool.

## Upstream cases

[Transport, resource, and lifecycle ledger](cases.tsv) records the verified Rust check or remaining gap for each of the 411 upstream cases. [API assertions](assertions.tsv) maps metadata and document checks. [PHP test harness cases](php-test-harness.tsv) record Composer, PHPUnit, ParaTest, and Carbon behavior. [Captured index definitions](index-definitions.jsonl) contains the mappings and settings produced by upstream case execution on a disposable Elasticsearch instance.

[Engine operations](operations.tsv) links document writes, collection cleanup, and named-index lifecycle checks. [Search pagination](../search/pagination.tsv) records snapshot and batch response checks.

The [collection write tests](../collection/README.md) cover validation, embeddings, source-aware patches and lifecycle hooks.

The [in-memory collection module](../../src/collection.rs) handles grouping, keying, and sparse conversions. [Collection parity](../collection/README.md#in-memory-collections)

## Remaining differences

See [search parity](../search/README.md) for search response and formatter coverage.
The [engine case ledger](cases.tsv) records the verified Rust checks and PHP-specific APIs. Initialized reqwest clients retain their redirect settings for unsigned requests. For signed requests with custom TLS settings, use `Client::with_http_builder`, which disables redirects. `with_http_errors(true)` returns a transport error with the status, redacted request details, and response body, including a 404 from an existence check.

Bulk results expose a generated ID and physical index in returned metadata. If a later batch fails, `Error::BulkInterrupted` retains earlier item results. A point-in-time scan closes its own snapshot when it finishes or when the callback breaks. Dropping an in-flight future leaves expiry to the engine's keep-alive.
