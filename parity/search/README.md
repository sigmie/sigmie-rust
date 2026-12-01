# Search parity

The search port builds native JSON and runs keyword requests through the engine client. The reference is the local Sigmie PHP working tree based on `f2b6538c`. Captures include the working tree's existing changes.

| Rust entry point | Behavior |
| --- | --- |
| `Properties`, `Field` | Declare mappings in order, restore stored field options, validate values and documents, and attach custom field queries. |
| `parse_filter`, `parse_sort`, `parse_facets` | Parse typed and nested operands, ordering, geo clauses and disjunctive facet selections. |
| `query`, `aggregation`, `analysis` | Build low-level JSON, register analyzers and normalizers, configure field pipelines, and restore stored analysis settings. |
| `Search` | Build hit and facet requests, execute a keyword search, format facets, page metadata, highlights and nested matches. |
| `SearchTemplate` | Build stored keyword and hybrid templates. Set `semantic_fields` to the index vector definitions. Save with `SearchTemplate::save`. The returned handle prepares parameters for render and execution and can retrieve or delete the stored source. |
| `MultiSearch` | Batch keyword searches and raw JSON, or iterate entries in order using a paged cursor or callback. |

## Evidence

[cases.tsv](cases.tsv) maps 471 distinct upstream PHPUnit case IDs to Rust checks. For recorded parser, validation and restoration calls, the check compares the Rust result to PHP's actual result. A row establishes the behavior exercised by its Rust test. A snapshot of one operation does not establish every assertion in its parent PHPUnit scenario.

| Reference | Checked inputs |
| --- | ---: |
| Filter, sort and facet selection calls | 163 calls from 94 cases |
| Mapped field validation | 239 inputs from 71 cases |
| Analysis component restoration | 74 definitions from 48 cases |
| Stored analysis settings | 15 upstream provider cases |
| Specialized requests | 22 field mappings and query shapes, plus 7 nested facet configurations |

Twenty-three offline tests run with the bundled PHP captures and shared request goldens. Eleven live tests cover engine behavior. They simulate mappings and analysis settings, analyze sample text, render Mustache search templates and index real documents. The stored hybrid test checks candidate filters, dimension matching, threshold scoring and pagination. The indexed keyword test checks nested hit offsets, disjunctive facet counts, grouped multi-search results and retrieval through a 65,537-value filter.

```bash
cargo test --offline --test search
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9200 \
  cargo test --offline --test search_live -- --ignored
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:9201 \
  cargo test --offline --test search_live -- --ignored
```

Use one engine variable per run. The indexed keyword test creates a uniquely named fixture index and leaves its lifecycle to the disposable instance. The stored hybrid test creates a unique index and script, then deletes both.

## Regenerate the captures

Run from the Rust checkout with a sibling PHP checkout and its Composer development dependencies. The PHP scripts inspect and execute reference code without writing to that checkout.

```bash
php parity/search/capture.php ../sigmie > parity/search/parsers.json
php parity/search/validation.php ../sigmie > parity/search/validation.json
php parity/search/restore.php ../sigmie > parity/search/restore.json
php parity/search/requests.php ../sigmie > parity/search/requests.json
php parity/search/stored-analysis.php ../sigmie > parity/search/stored-analysis.json
php parity/search/coverage.php > parity/search/cases.tsv
php parity/search/coverage.php --open > parity/search/open-cases.txt
```

## Remaining parity work

[open-cases.txt](open-cases.txt) lists all 921 distinct upstream case IDs without a mapping in this ledger across its 24 search-related test classes. The list includes cases that touch collection, semantic or analytics work tracked by other suites.

All 36 upstream TemplateTest case IDs have corresponding Rust checks, including highlighted hits, completion suggestions, missing scripts and default facet execution.
- Multi-search supports eager, lazy and callback iteration for raw and keyword entries. The standalone response formatter supports raw and keyword entries. Analytics entries compile and format their dashboard widgets in the same batch.
- The query, aggregation and analysis builders accept arbitrary native JSON. Several PHP fluent conveniences and widgets still require callers to supply native options. Both aggregation test classes now have Rust checks. The remaining query cases identify combinations that still need verification.
- Date validation covers selected calendar, ISO, epoch and date-math formats. PHP date-object conversion, engine-specific date boundary behavior, and Unicode case folding require additional parity work.
- Mappings authored with `Properties::new` preserve declaration order. Restoring from a `serde_json::Value` uses that value's object iteration order. Generated index metadata identifies the Rust crate version.
- End-to-end evidence covers nested selection, facet counts and term chunking on Elasticsearch 9.1.3 and OpenSearch 3.2.0. The unmatched cases include additional query combinations, cursor/collapse behavior, mapping restoration and formatting edge cases.
