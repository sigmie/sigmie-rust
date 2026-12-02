# Search parity

The search port builds native JSON and runs keyword requests through the engine client. See [PHP capture and replay](../README.md) for the reference checkout and producers.

| Rust entry point | Behavior |
| --- | --- |
| `Properties`, `Field` | Declare mappings in order, restore stored field options, validate values and documents, and attach custom field queries. |
| `parse_filter`, `parse_sort`, `parse_facets` | Parse typed and nested operands, ordering, geo clauses and disjunctive facet selections. |
| `query`, `aggregation`, `analysis` | Build low-level JSON, register analyzers and normalizers, configure field pipelines, and restore stored analysis settings. |
| `Search` | Build hit and facet requests, execute a keyword search, format facets, page metadata, highlights and nested matches. |
| `SearchTemplate` | Build stored keyword and hybrid templates. `SigmieIndex::search_template` supplies the index schema, engine, and configured vector definitions. Save with `SearchTemplate::save`. The returned handle renders, executes, retrieves, or deletes the stored template. |
| `MultiSearch` | Batch keyword, semantic, raw, analytics, and custom entries. Keyword and semantic results retain their search context. Iterate supported entries in order using a paged cursor or callback. |

A native hit retains the engine’s numeric `18446744073709551615` in its source and sort cursor. `SearchResult::facets()` returns the formatted facet values with native numbers. `SearchResult::php()`, `Search::execute`, `Search::format_response`, and `PreparedSemanticSearch::execute` represent integers above `i64::MAX` as decimal strings. The formatted half of `Search::execute_with_raw` uses that same PHP representation.

`MultiSearch::execute` and `MultiSearch::format_response` keep native integers for batch entries. `MultiSearch::format_php_response` applies PHP integer decoding to captured entries and reduces raw query entries to a search summary.

## Evidence

[cases.tsv](cases.tsv) maps builder, parser, validation, and restoration cases to Rust checks. For recorded calls, the check compares Rust output to the PHP result.

| Reference | Checked inputs |
| --- | ---: |
| Filter, sort and facet selection calls | 163 calls from 94 cases |
| Mapped field validation | 239 inputs from 71 cases |
| Analysis component restoration | 74 definitions from 48 cases |
| Stored analysis settings | 15 upstream provider cases |
| Specialized requests | 22 field mappings, 22 query shapes, and 7 nested facet configurations |
| Live parser capture | 892 searches and 1,337 parser calls |
| Search correctness capture | 77 parser calls from 37 PHPUnit IDs |

Offline tests replay PHP fixtures. Live tests simulate mappings and analysis settings, analyze sample text, render Mustache search templates, and index real documents. The stored hybrid test checks candidate filters, dimension matching, threshold scoring and pagination. The indexed keyword test checks nested hit offsets, disjunctive facet counts, grouped multi-search results and retrieval through a 65,537-value filter.

```bash
cargo test --offline --test search
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 \
  cargo test --offline --test search_live -- --ignored
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:9201 \
  cargo test --offline --test search_live -- --ignored
```

Use one engine variable per run. The indexed keyword test creates and deletes a uniquely named fixture index. The stored hybrid test creates a unique index and script, then deletes both.

## Coverage and API differences

The [search contracts](search-cases.tsv), [live parsers](parser-cases.tsv), and [pagination](pagination.tsv) ledgers link the checks for those behaviors. The [response](response-status.tsv) and [ranking and batch](ranking-and-batch-status.tsv) ledgers explain API differences.

Run `php parity/status.php --open` from the repository root for partial, adapter, language-specific, and unmapped PHPUnit IDs.

Authored mappings preserve declaration order. Restoring from a `serde_json::Value` uses that value's object iteration order. Generated index metadata identifies the Rust crate version.
