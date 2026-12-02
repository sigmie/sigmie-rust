# PHP parity evidence

Each domain ledger links a PHPUnit ID to the Rust check and any known difference. For example, [search pagination](search/pagination.tsv) maps the failed snapshot open case to a loopback HTTP test that verifies the client sends no search request.

Run these commands from the Rust checkout.

```bash
php parity/status.php
php parity/status.php --open
php parity/status.php --check
```

The report counts distinct PHPUnit IDs, including named and numbered data sets. A mapped case has a Rust check for the stated behavior. A partial case has a check and a documented gap. An adapter case records a Rust equivalent with an observable difference. Language-specific cases identify contracts tied to the PHP runtime or its test framework. A case with multiple ledger rows takes the strongest recorded classification. Use `--check` to verify every PHPUnit ID and Rust test name against the inventory and Cargo's registered tests. It lists tests, so it needs cached Cargo dependencies and no engine connection.

In a ledger, `engine_wire::pagination::test_failed_pit_open_stops_before_searching` names the Cargo test target followed by the exact test name. Run it with `cargo test --offline --test engine_wire -- pagination::test_failed_pit_open_stops_before_searching --exact`. A `lib::` entry uses `cargo test --offline --lib`. Some checks require an engine and carry Rust's `#[ignore]` attribute. See the [engine](engine/README.md), [search](search/README.md), [semantic](semantic/README.md), and [collection](collection/README.md) run commands.

## Feature coverage

The reference is the core `sigmie/sigmie` PHP source, including its non-PHPUnit entry points. Use these checks alongside the case inventory:

| Workflow | Evidence |
| --- | --- |
| Index lifecycle, transport, document writes and hooks | [Wire tests](../tests/engine_wire.rs), [live index lifecycle](../tests/engine_live.rs), [collection hooks and rebuilds](../tests/collection_wire.rs). Request signing uses a loopback signer. |
| Mappings, analysis, queries, filters, facets, templates and batch search | [Search contracts](../tests/search/contracts.rs), [language presets](../tests/search/analysis.rs), [stored templates and indexed results](../tests/search_live.rs). |
| Embeddings, image inputs, reranking, recommendations and classification | [Semantic tests](../tests/semantic.rs), [provider requests](../tests/semantic_providers.rs), [PHP reranker payload](semantic/rerank.json). Provider responses use local fixtures. |
| Analytics, recipes and dashboards | [Per-widget evidence and compatibility boundaries](analytics/audit.md). |
| AI search tools and retrieval context | [Tool contract checks](../tests/ai.rs), [scope and output ledger](ai/index.tsv), [PHP prompt fixture](ai/context.json). |

The catalog, CRUD, keyword filters and facets, alias lifecycle, and stored keyword templates also ran on Elasticsearch 7.17.29, Elasticsearch 8.17.0, and OpenSearch 2.19.4. The older-engine checks cover these workflows only. On Elasticsearch 7.17.29, Rust treats aborting an already-promoted rebuild as a completed cleanup. The PHP reference returns a missing-alias error in that case. Both preserve the live index.

The Laravel Scout driver and Magic Tags ship as separate packages. The core AI tool schemas and results are in scope. Live AWS IAM authentication, managed serverless endpoints, and commercial model responses use different verification environments from the local engine suites.

## Verify the PHP reference

The [source patch](php-source.patch) and [Composer lockfile](composer.lock) reproduce the PHP checkout used to record the fixtures. Create a disposable checkout from the Rust repository root:

```bash
out=$(mktemp -d)
php_root="$out/sigmie-php"
git clone --quiet https://github.com/sigmie/sigmie.git "$php_root"
git -C "$php_root" checkout --quiet --detach f2b6538c38faebe0141e8b621a18c536a38e097e
git -C "$php_root" apply "$PWD/parity/php-source.patch"
cp parity/composer.lock "$php_root/composer.lock"
composer --working-dir="$php_root" install --no-interaction
touch "$php_root/.env"  # PHPUnit loads this file during live captures.
php parity/source.php "$php_root"
```

The verifier checks the source and tests against the [capture manifest](php-source.json). The captures use PHP 8.5.10, PHPUnit 9.6.39, PHP-Parser 5.9.0, Carbon 3.15.1, and sigmie/http 1.0.1. Live PHP producers use Elasticsearch 9.1.3. All producers write to standard output except the engine capture, which takes an output path.

## Capture offline fixtures

In the same shell, run the producers for the fixtures you need. These captures use PHP parsers, builders, or PHPUnit inputs and require no search engine.

```bash
set -euo pipefail

php parity/ai/context.php "$php_root" > "$out/context.json"
php parity/ai/index-schema.php "$php_root" > "$out/index-schema.json"
php parity/analytics/capture-request.php "$php_root" > "$out/request.jsonl"
php parity/analytics/kpi.php "$php_root" > "$out/kpi.json"
php parity/analytics/recipe.php "$php_root" > "$out/recipe.jsonl"
php parity/collection/validation.php "$php_root" > "$out/collection-validation.json"
php parity/golden/dump.php "$php_root" > "$out/golden-requests.json"
php parity/search/capture.php "$php_root" > "$out/parsers.json"
php parity/search/requests.php "$php_root" > "$out/search-requests.json"
php parity/search/restore.php "$php_root" > "$out/restore.json"
php parity/search/stored-analysis.php "$php_root" > "$out/stored-analysis.json"
php parity/search/validation.php "$php_root" > "$out/search-validation.json"
php parity/semantic/dump-rerank.php "$php_root" > "$out/rerank.json"
php parity/semantic/dump.php "$php_root" > "$out/queries.json"

(cd "$php_root" && vendor/bin/phpunit --do-not-cache-result --list-tests) |
    sed -n 's/^ - Sigmie\\Tests\\//p' |
    sed 's/ with data set //g' > "$out/phpunit-cases.txt"
```

For example, `cmp parity/semantic/queries.json "$out/queries.json"` verifies the captured vector mapping and query JSON. Names with a domain prefix in the scratch directory correspond to that domain's fixture. `php parity/analytics/tool-metadata.php "$php_root"` prints the PHP tool's schema and description for comparison with the native metadata assertions.

## Capture live fixtures

The shell function below starts and removes a separate loopback Elasticsearch container for each producer. Upstream PHPUnit setup can delete indices on its configured endpoint. The search, parser, and engine producers require a named local Docker container for that reason.

```bash
capture_live() (
    set -e
    oracle="sigmie-rust-$1-oracle-$(basename "$out" | tr -cd '[:alnum:]')"
    docker run --detach --rm --name "$oracle" --publish 127.0.0.1::9200 \
        --env discovery.type=single-node --env xpack.security.enabled=false \
        --env 'ES_JAVA_OPTS=-Xms512m -Xmx512m' \
        docker.elastic.co/elasticsearch/elasticsearch:9.1.3 > /dev/null
    trap 'docker stop "$oracle" >/dev/null' EXIT

    binding=$(docker port "$oracle" 9200/tcp)
    curl --fail --silent --show-error --retry 60 --retry-delay 1 \
        --retry-all-errors --max-time 10 \
        "http://$binding/_cluster/health?wait_for_status=yellow&timeout=5s" > /dev/null

    case "$1" in
        search)
            php parity/search/capture-search-contracts.php "$php_root" "$oracle" \
                > "$out/search-contracts.jsonl"
            ;;
        parser)
            php parity/search/capture-live-parsers.php "$php_root" "${binding##*:}" "$oracle" \
                > "$out/parser-capture.json"
            php parity/search/capture-live-parsers.php "$php_root" "${binding##*:}" "$oracle" \
                '' search-correctness > "$out/correctness-parsers.json"
            ;;
        engine)
            php parity/engine/check-php.php "$php_root" "$oracle" "$out/index-definitions.jsonl"
            ;;
        analytics)
            php -d date.timezone=UTC parity/analytics/capture-tool.php "$php_root" "http://$binding" \
                > "$out/tool.jsonl"
            php -d date.timezone=UTC parity/analytics/capture-windows.php "$php_root" "http://$binding" \
                > "$out/windows.json"
            ;;
    esac
)

capture_live search
capture_live parser
capture_live engine
capture_live analytics
```

The search contract producer runs `SearchTest` and `SearchCorrectnessTest` and records keyword requests, response formatting, and bounded datasets. The live parser producer records HTTP searches and parser input or output. Its second mode reads [37 specific PHPUnit IDs](search/correctness-parser-cases.txt). The analytics tool producer reads upstream tool tests and runs synthetic widget inputs on generated indices. It keeps a `{today}` marker for the relative-date case.

The live search, parser, and index definition fixtures contain generated document or component names. Those names can change the lookup keys used to store datasets. Review fresh capture differences in their referenced records and run the matching Rust suites against the candidate fixtures before replacing the snapshots.

| Fixture | Rust replay |
| --- | --- |
| [Search contracts](search/search-contracts.jsonl) | `cargo test --offline --test search search_contracts -- --include-ignored` |
| [Live parser searches](search/parser-capture.json) and [correctness calls](search/correctness-parsers.json) | `cargo test --offline --test search parser_parity:: -- --include-ignored` |
| [Index definitions](engine/index-definitions.jsonl) | `cargo test --offline --test engine_live php_ -- --ignored` |
| [Analytics tool](analytics/tool.jsonl) | `cargo test --offline --test analytics tool::php_tool_results -- --ignored --exact` |
| [Analytics time windows](analytics/windows.json) | Run the [dashboard checks](analytics/audit.md#reproduce) to compare boundaries and the hits they select. |
| [Semantic queries](semantic/queries.json) | `cargo test --offline --test semantic` |

For live Rust checks, supply disposable endpoints through `SIGMIE_TEST_ELASTICSEARCH` and `SIGMIE_TEST_OPENSEARCH` as required by the test. Analytics tool replay uses `SIGMIE_TEST_URL` for its Elasticsearch endpoint.
