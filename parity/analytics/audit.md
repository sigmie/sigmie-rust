# PHP and Rust analytics audit

The audit compares the current PHP analytics source, documentation, and tests with the Rust request, recipe, dashboard, and widget paths. PHP live captures use Elasticsearch 9.1.3 at `127.0.0.1:9277`. The capture and Rust replay each create and delete their own named fixture indices.

| Widget | Query and result evidence |
| --- | --- |
| KPI and KPI delta | Document count, field value count, distinct values, numeric metrics, nested sums, document and item filters, and current and previous periods. |
| Trend, grouped trend, and cumulative | Calendar and fixed intervals, half-open windows, date-value clipping, zero fill, nested measurements and groupings, minimum trend population, and cumulative overflow. |
| Breakdown, multi breakdown, and union breakdown | Ranking, native tie order, missing metrics, mapped terms, aliases, composite keys, and deduplication across fields. Includes same-item metrics and cross-scope root counts. |
| Grouped metrics | Ranking and limits, counts and populations, reserved names, aliases, missing values, and metrics in the item, root, and sibling scopes. |
| Distribution and histogram metric | Sparse and occupied numeric buckets, missing metric values, field counts, nested measurements, and a width of 5,000,000,000. |
| Percentiles and stats | Numeric and date percentiles, requested label order, scientific notation, finite extrema, and nested values. |
| Table and funnel | Document results, nested filters, nested table sorting, fields, source object keys, and conversion rates with an empty first step. |
| Heatmap, retention, and geo | Same-item and reverse-nested heatmaps, nested cohort dates and root IDs, and nested geohash grids with both document counts and sums. |

`tool.jsonl` contains 111 PHP captures across all 18 widgets. `request.jsonl` contains 169 cases after the contract header. `recipe.jsonl` contains 273 validations, identity checks, and bindings. The Rust suite also runs a bound recipe against Elasticsearch and exercises dashboard batching beside an independent rows query.

`contracts.tsv` links the added contract probes to their replay tests. The PHPUnit ledgers use IDs from `phpunit-cases.txt`.

## Regressions fixed

| Case | Before | Verified behavior |
| --- | --- | --- |
| Mixed nested and root conditions in OR branches | KPI read 3 hours. | KPI reads all 6 hours of the two matching documents. |
| Grouped trend with `min_doc_count=2` | Each one-document group lost its time series. | Each group returns four daily points. |
| January 1 date-only dashboard in New York | Hits selected January 2. | Hits and trend select January 1. The trend labels the stored UTC day. |
| Widget-specific February 2024 period | The previous window started January 1. | The previous window starts January 3 and spans 29 days. The dashboard-wide named period still compares to January. |
| Text dimensions and metrics through `Dashboard` | A distinct metric used the text path. Normalized aliases repeated native buckets. | Query and output use the keyword path. Aliases replace their normalized source keys. |
| Direct dashboard scope validation and hits | An unmapped nested timeline reached Elasticsearch. Hit metadata was absent and widget names sorted alphabetically. | Scope validation rejects unreadable paths. Hit results include `took` and `timed_out`. Widget replacement keeps the original insertion position. |
| Saved recipe with a generated keyword suffix | Rust accepted `label.keyword` as a declared argument. | Both validate against the declared fields used for the recipe fingerprint. |
| Small percentile labels and wide histogram buckets | A percentile key used decimal notation and widths above `u32::MAX` failed. | Percentile keys use PHP JSON number formatting and wide histogram widths reach Elasticsearch. |

## Incomplete search responses

The PHP probe sends HTTP 200 with a hit in each response. PHP `Analytics::getWithHits()`, `Sigmie::rawQuery()`, and a `NewMultiSearch::newAnalytics()` slot all reject `timed_out: true` and a response with one failed shard out of two. Rust rejects both on the same entry points and keeps the response in `EngineError::payload`, including `timed_out`, `_shards.failed`, and the shard failure reason. A complete response returns hits, `took`, and `timed_out: false`. See [the PHP capture](capture-windows.php) and [the Rust wire test](../../tests/engine_wire/batch_search.rs).

The standalone PHP and Rust dashboard formatters accept the same supplied payloads. The timeout fixture returns KPI value `12`, hit `1`, `took: 3`, and `timed_out: true`. The failed-shard fixture returns the same widget and hit with `timed_out: false`. Network response validation rejects both payloads. See [the captured inputs and outputs](windows.json) and [the offline replay](../../tests/analytics.rs).

## Custom window formats

```rust
use sigmie::analytics::WindowFormat;

window.format = WindowFormat::custom(r"d/m/Y \a\t H:i:s.v O")?;
```

Set the timeline field's mapping format to accept the rendered text, such as `dd/MM/uuuu 'at' HH:mm:ss.SSS xx`. The range sends an inclusive `gte` and an exclusive `lt`. A widget's comparison subtracts elapsed time before rendering its previous bound.

Custom patterns render PHP's date, clock, timezone, and composite tokens. Partial patterns and embedded `c`, `r`, and `U` render as in PHP. A backslash escapes the next character. Rust rejects NUL and a trailing unpaired backslash because they produce input that PHP's clipping parser rejects with a `ValueError`. PHP ATOM selects the built-in ISO format and retains fractional precision.

Histogram clipping reparses the text using PHP's epoch defaults and UTC for an omitted timezone. Whole-pattern `c` and `r` use the corresponding expanded parse patterns. On parse failure, clipping uses the input instant. The engine applies the mapping to the rendered range. [PHP formatting tokens](https://www.php.net/manual/en/datetime.format.php), [PHP parse rules](https://www.php.net/manual/en/datetimeimmutable.createfromformat.php).

| Input start in New York | Pattern and rendered `gte` | Histogram start | Hit IDs |
| --- | --- | --- | --- |
| February 20, 2024 at 04:15 | `Y-m` gives `2024-02` | February 1 at 00:00 UTC | 2, 3 |
| March 10, 2024 at 11:00:00.123456 | `Y-m-d h:i:s A e` gives `2024-03-10 11:00:00 AM America/New_York` | 11:00:00 at −04:00 | 2, 3 |
| January 2, 2024 at 12:00:00.123456 | `Y-m-d I` gives `2024-01-02 0` | 12:00:00.123456 at −05:00 | 1, 2, 3 |

The [PHP fixture](windows.json) covers 66 pattern and instant combinations and seven live windows. It checks DST folds and gaps, historical sub-minute offsets, expanded and negative years, literal controls, greedy numeric parsing, and calendar days stored at UTC midnight. The live replay compares both range bounds, the previous range, clipping script instants, and histogram extended bounds. It also compares hit IDs and widgets on both engines, with single and multi-valued dates around each boundary.

### Date limits

| Representation | Inclusive range |
| --- | --- |
| Chrono UTC instant | `-262143-01-01T00:00:00Z` through `+262142-12-31T23:59:59.999999999Z` |
| PHP 64-bit Unix seconds | `-9,223,372,036,854,775,808` through `9,223,372,036,854,775,807` seconds, or `-292277022657-01-27T08:29:52Z` through `+292277026596-12-04T15:30:07Z` at whole seconds |
| PHP histogram milliseconds | The same signed integer limits in milliseconds, or `-292275055-05-16T16:47:04.192Z` through `+292278994-08-17T07:12:55.807Z` at millisecond precision |

Rust also needs the calculated previous bound and the displayed local dates to fit Chrono. Chrono's fixed offsets run from `-23:59:59` to `+23:59:59`. PHP's formatter emits up to six fractional digits in custom patterns. The built-in ISO path can retain the window's nanosecond remainder. Mapping types impose their own limits, including Elasticsearch's narrower `date_nanos` range. [Chrono date limits](https://docs.rs/chrono/0.4.45/chrono/struct.NaiveDate.html#associatedconstant.MIN), [PHP timestamp limits](https://www.php.net/manual/en/datetime.gettimestamp.php), [Elasticsearch date_nanos](https://www.elastic.co/docs/reference/elasticsearch/mapping-reference/date_nanos).

Named zones use the timezone data bundled with Chrono TZ. Different timezone datasets can produce different historical offsets. For example, at `1880-01-02T00:00:00Z` in Accra, Chrono TZ 2025b gives `Z = -968` and PHP TZDB 2026.3 gives `Z = -52`. The parser uses [PHP's first offset for each abbreviation](../../src/analytics/window/custom/php-zone-abbreviations.tsv) so an abbreviation such as `CST` resolves as it does in PHP.

## Engine verification

The regression tests rejected `h` and returned `Search returned incomplete results.` on the snapshot before this change. The same tests pass with the revised formatter. The offline test also fails on the committed base, where the dashboard omits `took` and `timed_out`.

The full analytics target passed 56 tests on each engine, with 111 PHP tool rows replayed per engine. All 144 wire tests passed, including the direct and batch analytics response cases. Live cases used unique fixture names and deleted their indices. The grouped metrics fixtures used three primary shards and zero replicas. On Elasticsearch, deterministic sales IDs route to all three shards, the winning group `A` spans shards 1 and 2, and the `Failed` alias spans shards 1 and 2. The grouped test asserts all three shards responded. It verifies `A` ranks first with count 3 and revenue 370, `Failed` has 3 documents and 1 measured value, and eligibility filtering selects `A` ahead of 101 singletons.

PHP 8.5.10 produced identical custom-window captures on Elasticsearch 9.1.3 at `:9277` and OpenSearch 3.2.0 at `:32805`. Against the Elasticsearch tool capture, OpenSearch differed in three of 111 rows. PHP and Rust agreed when each ran against OpenSearch.

| Case | Elasticsearch 9.1.3 | OpenSearch 3.2.0 |
| --- | --- | --- |
| Default amount percentiles (95th, 99th) | 180, 196 | 200, 200 |
| Custom amount percentiles (90th) | 160 | 200 |
| Cumulative daily medians, January 1–4 | 15, 15, 55, 55 | 25, 25, 65, 65 |

## Remaining differences

- PHP-native non-finite floats cannot appear as JSON numbers. The JSON object cases for filters, fields, and a missing metric run in Rust. PHP and Rust report different validation errors for the latter two cases.
- The request records also track PHP runtime precision settings and unknown numeric-key ordering.

## Reproduce

```sh
php_root=../sigmie
export SIGMIE_TEST_URL=http://127.0.0.1:9277
php parity/analytics/capture-request.php "$php_root"
php parity/analytics/recipe.php "$php_root"
php parity/analytics/capture-tool.php "$php_root" "$SIGMIE_TEST_URL"
php parity/analytics/capture-windows.php "$php_root" "$SIGMIE_TEST_URL" | cmp parity/analytics/windows.json
cargo test --test analytics -- --include-ignored --test-threads=1
cargo test --test engine_wire

export SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:32805
os_oracle=$(mktemp)
SIGMIE_TEST_ENGINE=opensearch php parity/analytics/capture-tool.php "$php_root" "$SIGMIE_TEST_OPENSEARCH" > "$os_oracle"
SIGMIE_TEST_ENGINE=opensearch php parity/analytics/capture-windows.php "$php_root" "$SIGMIE_TEST_OPENSEARCH" | cmp parity/analytics/windows.json
SIGMIE_TEST_ENGINE=opensearch SIGMIE_TEST_URL="$SIGMIE_TEST_OPENSEARCH" SIGMIE_TEST_ANALYTICS_ORACLE="$os_oracle" \
  cargo test --test analytics -- --include-ignored --test-threads=1
rm "$os_oracle"
```

Regenerate the abbreviation table from PHP with this command.

```sh
php -r 'foreach (timezone_abbreviations_list() as $name => $zones) printf("%s\t%d\t%d\n", $name, $zones[0]["offset"], $zones[0]["dst"]);' \
  > src/analytics/window/custom/php-zone-abbreviations.tsv
```
