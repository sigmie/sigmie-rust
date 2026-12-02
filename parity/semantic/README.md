# Semantic search parity

The Rust port exposes semantic mappings, document embedding, vector pools, search requests, provider transports, reranking, recommendations and classification through `sigmie::semantic`. It shares vector math with `sigmie::vector`, search clauses with `sigmie::search`, and the engine client for recommendation retrieval.

## Reproduce

```bash
php parity/semantic/dump.php ../sigmie | cmp - parity/semantic/queries.json
php parity/semantic/dump-rerank.php ../sigmie | cmp - parity/semantic/rerank.json
cargo test --offline --test semantic --test semantic_providers --test collection_wire
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9277 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:32783 \
  cargo test --offline --test semantic -- --ignored
```

The fixture comes from PHP request builders. It records full mapping and request bodies for Elasticsearch and OpenSearch. The Rust suite compares the entire `query`, `knn`, and `_embeddings` mapping values. It compares JSON integers and floats by numeric value.

The [reranker fixture](rerank.json) captures the YAML strings PHP `NewRerank` produces from decoded search hits. The Rust test compares the exact strings received by the provider, including source order, selected field order, scalar quoting, and nested flow values. Symfony emits `{  }` for both empty maps and empty arrays.

Native engine hits preserve signed and unsigned 64-bit integers. The retrieval JSON and reranker YAML quote integers above `i64::MAX` as decimal strings, including nested values. For example, both prompts quote `18446744073709551615`, while the editable hit retains its numeric type. Integer literals below `i64::MIN` or above `u64::MAX` decode to exact decimal strings. Fractional and exponent literals use finite `f64` precision. As in PHP, the integer literal `-0` decodes to zero. The floating-point literals `-0.0` and `-0e0` retain their negative sign. A caller that constructs a hit from an already rounded float has lost the original digits.

Live checks passed on Elasticsearch 9.1.3 and OpenSearch 3.2.0. Both engines ranked negative dot products, searched a filtered image index, and returned recommendations with the seed excluded. A separate fixture verified pagination, collapse and scoring across two vector fields. Batched searches preserved disjunctive facet counts and kept the next search aligned. The checks use deterministic embeddings and delete their disposable indices.

## PHPUnit cases

The [vector and document behavior ledger](behavior.tsv) identifies the Rust check and evidence for each case it covers. See the [provider](providers.tsv), [provider API differences](providers-status.tsv), [adapter integration](adapter-integrations.tsv), and [semantic search](search.tsv) ledgers for the remaining classifications. The [PHP capture guide](../README.md) identifies the reference revision and working-copy files.

When a combo selects an entire flattened object, it joins scalar values in source order. For example, a label of `report` followed by authors `Ada` and `Grace` yields `report Ada Grace`.

## Image preprocessing

The [image fixtures](../../tests/semantic/image.rs) use results from PHP 8.5.10 and GD 2.3.3. MIME detection checks caller-provided bytes, HTTP(S) responses, or decoded base64 input. Data URIs keep the supplied header and compact the payload. Raw base64 gets a header with the detected MIME type. Infinity sends an image string with image modality. Jina sends a URI for URLs and encoded inputs, and a blob for caller-provided bytes or bytes loaded through `ImageInput::from_trusted_path`. The [provider tests](../../tests/semantic_providers.rs) check these payloads without calling either service.

Resize accepts JPEG, PNG, GIF, BMP, static WebP, and type 0 WBMP. GIF uses the first frame's dimensions. A valid WBMP can resize directly even when fileinfo classifies it as `application/octet-stream` and fetch rejects it. SVG, TIFF, ICO, JPEG XL, and animated WebP can pass MIME detection and fail resize. Both resize backends reject GD2, which was disabled in the reference PHP build. [PHP's GD decoder list](https://github.com/php/php-src/blob/PHP-8.5/ext/gd/gd.c)

Resize preserves the aspect ratio with PHP's floating-point truncation, keeps each side at least one pixel, and never enlarges the source. Both backends composite onto white and encode JPEG at quality 60. When the result exceeds 100,000 base64 characters, `process_image` repeats the resize on the original input with a 128-pixel cap.

The default Rust codecs recognize AVIF for forwarding. AVIF resize requires `php-gd`. The default JPEG encoder uses 4:4:4 chroma sampling. The reference GD build uses libjpeg with 4:2:0, so default JPEG bytes and retry decisions can differ from PHP.

Enable `php-gd` to use system libgd for decoding, resampling, and JPEG encoding through `resize_image` and `process_image`. Install a C compiler, `pkg-config`, and the libgd 2.3.3 or later and libavif 0.9.3 or later development packages (`gdlib` and `libavif` in pkg-config). Use a libgd build with JPEG and AVIF support. The GD backend checks input length and image dimensions before decoding. It accepts up to 64 MiB of encoded input and 33,554,432 source pixels. The selected native codecs determine the exact bytes.

The byte comparison uses PHP 8.5.10 and the same system libgd 2.3.3 and codecs as Rust. It compares AVIF and the common resize formats against PHP and verifies the retry at 100,000 and 100,004 base64 characters. Set `SIGMIE_PHP_ROOT` to the reference checkout if it is outside `../sigmie`. PHP is required for this comparison only.

```sh
cargo test --features php-gd --test semantic gd_jpeg_and_retry_boundary_match_php_byte_for_byte -- --ignored
```

Rust uses a subset of PHP fileinfo's magic rules. Detection of uncommon formats, codec variants, and malformed streams depends on the PHP build's magic database and decoders. URL parser behavior can differ on edge cases.

Rust requires an explicit image query or an image field to dispatch an image embedding. A text value stays literal even if it matches an image URL, path, or encoded image. The vector pool includes modality in its key. PHP infers modality from the string.

Image fields configured for embedding and the string image helpers accept HTTP(S) URLs, image data URIs, and base64 images. They reject local paths and `file://` URLs. Load application-selected paths through `ImageInput::from_trusted_path`, or supply bytes with `ImageInput::from_bytes`. Use `ImageInput::uri` to store those bytes as a data URI in a JSON image field.

## Remaining verification and differences

- Paid and self-hosted providers use mocked response bodies and loopback HTTP. Actual service responses and model availability remain unverified.
- The Rust document processor takes merged JSON and optional changed paths. The [collection write tests](../collection/README.md) cover stored source, patch-supplied embeddings, field validation and collection hooks.
- The Rust APIs use futures and typed inputs. PHP promise chaining, mixed or sparse PHP array keys, and legacy duplicate embedding API classes remain outside this port.
- PHP deprecates its `NewTemplate` builder, which uses PHP's `SearchTemplate` to emit and save Mustache. Rust's `SearchTemplate` supports the engine contract for saving, rendering, and executing stored Mustache search templates.
- The Rust testing module includes deterministic embedding, image and reranking providers with call history.
