# Sigmie for Rust

Sigmie builds Elasticsearch and OpenSearch requests from field definitions, keyword queries, filters, and facets. The Rust port follows the behavior of the [Sigmie PHP library](https://github.com/sigmie/sigmie). The public API is a native Rust crate.

Use Rust 1.88 or later. To add the local crate to an application in a sibling directory, run:

```sh
cargo add sigmie --path ../sigmie-rust
```

## Use Sigmie in Laravel Rust

The [`sigmie-laravel` crate](crates/sigmie-laravel/) registers Sigmie as a Laravel search driver. Add `SigmieServiceProvider` to your app, set `SEARCH_ENGINE=sigmie`, and search through your model:

```rust
let page = Product::search("tea").filter(Product::published.eq(true)).paginate(15).await?;
```

Laravel's `search:import` command and model events use the same driver. The [runnable Laravel application](crates/sigmie-laravel/tests/acceptance/) demonstrates SQLite model synchronization and HTTP pagination on Elasticsearch and OpenSearch. The adapter requires Rust 1.99 or later.

## Try a product search

The [catalog example](examples/catalog.rs) creates a disposable index, writes two products, and searches for `Trail` with the filter `brand:Summit`. It prints `Trail backpack` and deletes the index it created.

```sh
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 cargo run --example catalog
```

The example requires permission to create, write, search, and delete an index on that endpoint.

## Use an index

`Sigmie::index` binds a name and field definitions to a client. The catalog example writes products with those fields and then reads a typed hit:

```rust
let search = catalog.search("Trail").filter("brand:Summit");
let results = search.get().await?;
let backpack = &results.hits()[0];
assert_eq!(backpack.document.id.as_deref(), Some("pack"));
```

For a keyword search, `search.request().await?` builds the request locally. On a completed search, `results.facets()` returns formatted facet counts and statistics. Use `results.raw()` for the engine response and `results.php()` for the PHP-compatible result. The [crate example](src/lib.rs) builds a request, and the [catalog](examples/catalog.rs) executes one.

A recoverable parser error, such as a filter on an unknown field, accompanies the hits in `results.diagnostics()`. Call `search.request().await?.strict()?` to reject these errors before sending a query. Transport and engine failures return `Err` from `get()`.

To update an index definition, call `catalog.update().await?`. Sigmie keeps the source write-blocked while it copies documents and switches the alias. If the reindex acknowledgement or task result is lost, Sigmie can replace the interrupted copy with a fresh generation. After an interrupted process or a persistent connection error, call `update()` again with the same definition.

Sigmie deletes abandoned destinations that used an attempt-specific write alias. It retains abandoned destinations from older updates that copied to a physical index name, because a task may still target that name.

| To | Start with |
| --- | --- |
| Write indexed documents | [`catalog.collect()`](src/engine/collection.rs). [Collection tests](tests/collection.rs) |
| Group values in memory | [`collection::Collection`](src/collection.rs). [Collection tests](tests/collection_memory.rs) |
| Run a semantic search | Configure [embedding providers and vectors](src/semantic/mod.rs) before creating the index, then call `catalog.search("Trail").semantic(&queries).get().await?`. [Semantic tests](tests/semantic.rs) |
| Build a dashboard | [`catalog.analytics()`](src/analytics/dashboard.rs). [Analytics tests](tests/analytics.rs) |
| Expose search to an AI tool | [`catalog.tools()`](src/ai.rs). [Tool tests](tests/ai.rs) |

Semantic queries distinguish text from images. Use `SemanticInput::Text` for text and `SemanticInput::image` for HTTP(S) URLs, image data URIs, and base64 images.

```rust
use sigmie::semantic::{SemanticInput, SemanticQuery};

let image = SemanticInput::image("https://example.com/cover.jpg")?;
let queries = [SemanticQuery::new(image)];
```

For a local image, use `ImageInput::from_bytes` or load a path chosen by your application with `ImageInput::from_trusted_path`. Pass the result to `SemanticInput::Image` for search or use `image.uri()` for a JSON image field. Custom embedding providers receive the modality in `EmbedInput::value`.

Enable the `php-gd` Cargo feature to resize AVIF and use PHP-compatible JPEG preprocessing with system libgd. The default build uses Rust image codecs. See the [native prerequisites and parity checks](parity/semantic/README.md#image-preprocessing).

## Analyze text in another language

Use a language preset on the index’s default analyzer or on a named field analyzer. The pipeline applies filters in declaration order. This Greek analyzer removes accents and normalizes final sigma before stemming:

```rust
use sigmie::search::analysis::{Language, LanguageFilter};

catalog.analysis.language = Some(Language::Greek);
catalog.analysis.pipeline("default")
    .language_filter(LanguageFilter::GreekLowercase, None)?
    .language_filter(LanguageFilter::GreekStopwords, None)?
    .language_filter(LanguageFilter::GreekStemmer, None)?;
```

The same API includes the English stemmers and German normalization filters. Supply a name in the second argument to register a filter under a custom name.

## Verify the port

Run `cargo test --locked --all-targets` for the offline suite and `cargo test --locked --doc` for the crate example.

The full suite creates and deletes indexes and stored scripts. Use disposable Elasticsearch and OpenSearch endpoints. Elasticsearch must provide the `first_line_with_letters` character filter. The provider TLS test starts the `openssl` command locally. Analytics uses `SIGMIE_TEST_URL` for Elasticsearch.

```sh
SIGMIE_TEST_URL=http://127.0.0.1:9200 \
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:9201 \
cargo test --locked --all-targets -- --include-ignored
```

The shared `search_live` target uses OpenSearch when both endpoints are set. To exercise it on each engine explicitly:

```sh
env -u SIGMIE_TEST_OPENSEARCH SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 \
  cargo test --locked --test search_live -- --ignored
env -u SIGMIE_TEST_ELASTICSEARCH SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:9201 \
  cargo test --locked --test search_live -- --ignored
```

The shared analysis fixtures use Elasticsearch when both endpoints are set, including the character-filter check above.

The [PHPUnit inventory](parity/phpunit-cases.txt) pins the upstream cases. Run `php parity/status.php` for counts by suite, or `php parity/status.php --open` for individual cases. A mapping identifies the Rust check and its exercised behavior. The [search](parity/search/README.md), [engine](parity/engine/README.md), [semantic](parity/semantic/README.md), [collection](parity/collection/README.md), and [analytics](parity/analytics/cases.tsv) records provide the fixtures and verification details.

Use the [capture and replay guide](parity/README.md) to verify the PHP source snapshot and reproduce the fixtures. `php parity/status.php --check` validates the ledger references against Cargo's test list.

The reference run used the local Sigmie PHP checkout based on `f2b6538c38fa`, including its working-tree changes, with PHPUnit 9.6.39. Elasticsearch 9.1.3 passed all 2,997 upstream executions (9,960 assertions). OpenSearch 3.2.0 completed with 9,926 assertions, ten upstream skips and zero failures. The inventory contains 2,876 distinct PHPUnit IDs because the upstream discovery list repeats some cases.
