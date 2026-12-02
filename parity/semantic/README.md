# Semantic search parity

The Rust port exposes semantic mappings, document embedding, vector pools, search requests, provider transports, reranking, recommendations and classification through `sigmie::semantic`. It shares vector math with `sigmie::vector`, search clauses with `sigmie::search`, and the engine client for recommendation retrieval.

## Reproduce

```bash
php parity/semantic/dump.php ../sigmie | cmp - parity/semantic/queries.json
cargo test --offline --test semantic --test semantic_providers --test collection_wire
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9277 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:32783 \
  cargo test --offline --test semantic -- --ignored
```

The fixture comes from PHP request builders. It records full mapping and request bodies for Elasticsearch and OpenSearch. The Rust suite compares the entire `query`, `knn`, and `_embeddings` mapping values. It compares JSON integers and floats by numeric value.

Live checks passed on Elasticsearch 9.1.3 and OpenSearch 3.2.0. Both engines ranked negative dot products, searched a filtered image index, and returned recommendations with the seed excluded. A separate fixture verified pagination, collapse and scoring across two vector fields. Batched searches preserved disjunctive facet counts and kept the next search aligned. The checks use deterministic embeddings and delete their disposable indices.

## PHPUnit cases

The [vector and document behavior ledger](behavior.tsv) identifies the Rust check and evidence for each case it covers. See the [provider](providers.tsv), [provider API differences](providers-status.tsv), [adapter integration](adapter-integrations.tsv), and [semantic search](search.tsv) ledgers for the remaining classifications. The [PHP capture guide](../README.md) identifies the reference revision and working-copy files.

When a combo selects an entire flattened object, it joins scalar values in source order. For example, a label of `report` followed by authors `Ada` and `Grace` yields `report Ada Grace`.

## Remaining verification and differences

- Paid and self-hosted providers use mocked response bodies and loopback HTTP. Actual service responses and model availability remain unverified.
- The Rust document processor takes merged JSON and optional changed paths. The [collection write tests](../collection/README.md) cover stored source, patch-supplied embeddings, field validation and collection hooks.
- The Rust APIs use futures and typed inputs. PHP promise chaining, mixed or sparse PHP array keys, legacy duplicate embedding API classes, and the deprecated Mustache template builder remain outside this port.
- The Rust image helper uses the Rust image codecs. The JPEG resize test checks dimensions and white compositing. GD byte-for-byte output and the full PHP finfo format list differ. SVG input decoding works, while SVG resize requires a raster decoder.
- Reranker requests use equivalent YAML scalar and flow values. Field key order and quoting can differ from Symfony YAML output. The Rust testing module includes deterministic embedding, image and reranking providers with call history.
