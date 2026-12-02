# Sigmie for Laravel Rust

Register the Sigmie search driver to index Laravel models in Elasticsearch or OpenSearch. Laravel loads the matching rows from your database in the order Sigmie returns their keys.

## Register the driver

Use Rust 1.99 or later and Laravel Rust 0.1.3. With the Sigmie checkout beside your application, add these dependencies.

```toml
[dependencies]
laravel = { package = "laravel-rust", version = "=0.1.3", features = ["search", "database-sqlite"] }
sigmie-laravel = { path = "../sigmie-rust/crates/sigmie-laravel" }
```

The adapter enables SQLite by default. For PostgreSQL or MySQL, set `default-features = false` on `sigmie-laravel` and enable the appropriate database driver on `laravel`.

```rust
use laravel::Application;
use sigmie_laravel::SigmieServiceProvider;

let app = Application::configure()
    .with_providers(|providers| {
        providers.add(SigmieServiceProvider);
    });
```

Select the driver in the application's environment. `SIGMIE_BACKEND` accepts `elasticsearch` (default) or `opensearch`. The endpoint defaults to `http://localhost:9200`.

```dotenv
SEARCH_ENGINE=sigmie
SIGMIE_BACKEND=elasticsearch
SIGMIE_ENDPOINT=http://localhost:9200
```

To configure the connection in Rust, set the provider's typed section.

```rust
use sigmie_laravel::{Backend, SigmieSettings};

let app = app.with_config(|config, _| {
    config.set(SigmieSettings::new("https://search.internal", Backend::OpenSearch));
});
```

`EngineConfig::custom("sigmie").settings(SigmieSettings::new(...))` overrides the section for this driver. The driver resolves the same `sigmie::Sigmie` singleton available through Laravel's container. For credentials, TLS, or a custom transport, register your configured `Sigmie` with `app.instance(...)` in `with_services`.

## Index and search a model

Mark each field with the operations the model supports.

```rust
use laravel::model::model;
use laravel::search::Searchable;

#[model(searchable)]
pub struct Product {
    pub id: i64,
    #[search]
    pub name: String,
    #[search(filterable)]
    pub published: bool,
    #[search(filterable, sortable)]
    pub rank: i64,
}

impl Searchable for Product {}
```

Create or update the mapping, then import existing rows. Laravel syncs later model changes through the same driver.

```sh
cargo run -- search:index Product
cargo run -- search:import Product
```

```rust
let page = Product::search("tea")
    .filter(Product::published.eq(true))
    .filter(Product::rank.ge(10))
    .order_by(Product::rank.asc())
    .paginate(2)
    .await?;
```

A search for `tea` matches `Cedar tea`. `#[search(prefix)]` matches the beginning of the field. `#[search(full_text)]` analyzes words and ranks matching documents. Text searches honor field weights. A field marked for both text and sorting or filtering uses a separate exact-value mapping.

The driver supports equality, inequalities, membership, and null filters. Sort ties resolve by model key descending. Text and semantic searches report exact totals and use the backend's configured result window. Integer keys use signed 64-bit values. String, UUID, and ULID keys use their literal text, up to 512 bytes.

Run `search:index` when you add a marked field. Run `search:import` to populate that field on existing documents. An incompatible mapping change requires a new index. `search:flush Product` removes the documents and keeps the mapping. `search:delete-index Product` removes the index itself.

## Search by application embeddings

Declare the embedding dimensions on the model, for example `#[model(searchable(embedding(dimensions = 3)))]`. Register the application's embedding function with `app.search().embed_with(...)`. Laravel supplies the vectors for both writes and queries. Blank document input has no vector. Cosine scoring requires finite, nonzero vectors.

```rust
let page = Recipe::search("pasta")
    .hybrid()
    .weights(1.0, 2.0)
    .min_similarity(0.7)
    .filter(Recipe::published.eq(true))
    .paginate(2)
    .await?;
```

`semantic()` scores every filtered document that has a vector by cosine similarity. `min_similarity(0.7)` includes scores of 0.7 and above. Omitting the cutoff includes all scored documents. Exact scoring scans the filtered candidates on each request.

`hybrid()` fuses the first 1,000 text matches and the first 1,000 semantic matches. For a hit at one-based rank `r`, each ranking contributes `weight / (60 + r)`. The combined ranking contains at most 1,000 unique documents. A document can qualify on text alone. The driver requires an application embedder for semantic and hybrid searches.

## Inspect responses and errors

`options(serde_json::json!({"explain": true}))` requests per-hit score explanations. The driver rejects other native option names. `raw()` returns backend JSON for text and semantic searches. Hybrid search returns a hits envelope with fused scores, the requested page, and the fused total.

Laravel errors expose the driver's `SearchError` through `downcast_ref`. Invalid search arguments and rejected requests return HTTP 422. An unavailable backend returns 503. Unexpected backend failures return 502. Backend failures preserve their original error as a source. Missing documents or indexes return empty search results.

Run the included Laravel application to exercise model writes, import, text search, and application embeddings against a live backend. [Acceptance application](tests/acceptance/README.md)
