# Sigmie for Rust

Sigmie builds Elasticsearch and OpenSearch requests from field definitions, keyword queries, filters, and facets. The Rust port follows the behavior of the [Sigmie PHP library](https://github.com/sigmie/sigmie). The port is in development.

## Try a product search

The [catalog example](examples/catalog.rs) creates a disposable index, writes two products, and searches for `Trail` with the filter `brand:Summit`. It prints `Trail backpack` and deletes the index it created.

```sh
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 cargo run --example catalog
```

The example requires permission to create, write, search, and delete an index on that endpoint.

## Use an index

`SigmieIndex` binds a name and a field blueprint to a client. Its collection validates writes against that blueprint. Its search builder uses the same fields for filtering, sorting and facets. The catalog example runs this query against the documents it just indexed.

```rust
let hits = catalog.find(|search| {
    search.query("Trail");
    search.filters = "brand:Summit".into();
}).await?;
```

For semantic search, register the vector definitions and embedding providers on the index before calling `create`. The same configuration is available to `collect` and `prepare_semantic_search`. The crate also exposes stored search templates, batched search, analytics dashboards, and AI search tools.

## Verify the port

Run the offline suite with `cargo test --locked --all-targets`. To include tests that exercise actual writes, index rebuilds and stored scripts, set both disposable engine endpoints. The analytics tests use `SIGMIE_TEST_URL` for Elasticsearch.

```sh
SIGMIE_TEST_URL=http://127.0.0.1:9200 \
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:9201 \
cargo test --locked --all-targets -- --include-ignored
```

The [PHPUnit inventory](parity/phpunit-cases.txt) pins the upstream cases. Run `php parity/status.php` for counts by suite, or `php parity/status.php --open` for individual cases. A mapping identifies the Rust check and its exercised behavior. The [search](parity/search/README.md), [engine](parity/engine/README.md), [semantic](parity/semantic/README.md), [collection](parity/collection/README.md), and [analytics](parity/analytics/cases.tsv) records provide the fixtures and verification details.
