# Laravel Rust search acceptance app

The app registers the Sigmie provider, migrates an in-memory SQLite database, and runs Laravel's search commands. The product test checks keyword search, typed filters, pagination, and create, update, and delete syncs.

The recipe test uses Laravel's `embed_with` hook with fixed three-dimensional vectors. A search for `pasta` matches `Carbonara` by vector, `Pasta` by text, and `Fresh pasta with basil` by both. The test checks similarity cutoffs, weights, pagination, and model sync. The embedder runs locally and makes no service calls.

The app follows the official Laravel Rust application skeleton and pins Laravel Rust 0.1.3. Use Rust 1.99 or later. [Laravel Rust skeleton](https://github.com/laravel/rust/tree/af5a71e6cc376e17101377af2498388d3012c1b6)

From the Sigmie repository root, run the test against a local Elasticsearch instance.

```sh
docker run --rm -d --name sigmie-laravel-elasticsearch \
  -p 127.0.0.1:9277:9200 -e discovery.type=single-node \
  -e xpack.security.enabled=false -e 'ES_JAVA_OPTS=-Xms512m -Xmx512m' \
  docker.elastic.co/elasticsearch/elasticsearch:9.1.3

SIGMIE_ENDPOINT=http://127.0.0.1:9277 SIGMIE_BACKEND=elasticsearch \
  cargo +stable test --locked \
  --manifest-path crates/sigmie-laravel/tests/acceptance/Cargo.toml --test catalog
```

For OpenSearch, use its endpoint and set `SIGMIE_BACKEND=opensearch`.

```sh
docker run --rm -d --name sigmie-laravel-opensearch \
  -p 127.0.0.1:9278:9200 -e discovery.type=single-node \
  -e DISABLE_SECURITY_PLUGIN=true -e 'OPENSEARCH_JAVA_OPTS=-Xms512m -Xmx512m' \
  opensearchproject/opensearch:3.2.0

SIGMIE_ENDPOINT=http://127.0.0.1:9278 SIGMIE_BACKEND=opensearch \
  cargo +stable test --locked \
  --manifest-path crates/sigmie-laravel/tests/acceptance/Cargo.toml --test catalog
```

If the backend is already running, skip `docker run` and use its endpoint. Wait for the backend to respond before running the test. Each run creates a uniquely named index and deletes it on success.
