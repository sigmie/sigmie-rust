# Sigmie for Rust

Sigmie builds Elasticsearch and OpenSearch requests from field definitions, keyword queries, filters, and facets. The Rust port follows the behavior of the [Sigmie PHP library](https://github.com/sigmie/sigmie). The port is in development.

## Try a product search

The [catalog example](examples/catalog.rs) creates a disposable index, writes two products, and searches for `Trail` with the filter `brand:Summit`. It prints `Trail backpack` and deletes the index it created.

```sh
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 cargo run --example catalog
```

The example requires permission to create, write, search, and delete an index on that endpoint.

## Verify the port

Run `cargo test --all-targets` for the offline tests. Live tests are marked ignored and require a disposable engine. For example:

```sh
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 cargo test --test engine_live elasticsearch_collection_and_search_contract -- --ignored
```

The [PHPUnit inventory](parity/phpunit-cases.txt) records the source cases. The [engine](parity/engine/README.md), [semantic search](parity/semantic/README.md), [search](parity/search/cases.tsv), and [analytics](parity/analytics/cases.tsv) records identify the behaviors checked so far.
