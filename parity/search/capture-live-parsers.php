<?php

declare(strict_types=1);

// Run the upstream suites on a fresh Elasticsearch container. The endpoint
// replacement and recording hooks apply only to classes loaded in this process.
use PHPUnit\Framework\Test;
use PHPUnit\Framework\TestCase as PhpUnitCase;
use PHPUnit\Framework\TestListener;
use PHPUnit\Framework\TestListenerDefaultImplementation;
use PHPUnit\Framework\TestResult;
use PHPUnit\Framework\TestSuite;

$root = realpath($argv[1] ?? '');
$port = filter_var($argv[2] ?? '', FILTER_VALIDATE_INT);
$container = $argv[3] ?? '';
if (!$root || !$port || !preg_match('/\Asigmie-rust-parser-oracle-[a-zA-Z0-9-]+\z/', $container)) {
    throw new InvalidArgumentException('Pass the upstream checkout, published port and disposable oracle container name.');
}
$binding = trim((string) shell_exec('docker port '.escapeshellarg($container).' 9200/tcp'));
if ($binding !== '127.0.0.1:'.$port) {
    throw new InvalidArgumentException('The port must belong to the named disposable oracle container.');
}

require $root.'/vendor/autoload.php';

function oracleClass(string $path, callable $rewrite): void
{
    eval(substr($rewrite(file_get_contents($path)), 5));
}

function oracleWrite($request, $response): void
{
    global $indices, $data;
    $path = trim($request->getUri()->getPath(), '/');
    $method = $request->getMethod();
    if ($method === 'PUT' && !str_contains($path, '/')) {
        $definition = json_decode((string) $request->getBody(), true);
        $indices[$path] = $definition;
        foreach (array_keys($definition['aliases'] ?? []) as $alias) {
            $indices[$alias] = $indices[$path];
        }
    }

    if (($method === 'PUT' || $method === 'POST') && str_contains($path, '/_doc/')) {
        $index = strstr($path, '/', true);
        $raw = $response->json();
        if (isset($raw['_id'])) {
            $data[$index][(string) $raw['_id']] = json_decode((string) $request->getBody());
        }
    }

    if (!str_ends_with($path, '_bulk')) {
        return;
    }
    $defaultIndex = strstr($path, '/', true);
    $lines = explode("\n", trim((string) $request->getBody()));
    $items = $response->json('items') ?? [];
    for ($cursor = 0, $position = 0; $cursor < count($lines); $position++) {
        $metadata = json_decode($lines[$cursor++], true);
        $operation = array_key_first($metadata);
        $item = $items[$position][$operation] ?? [];
        $index = $metadata[$operation]['_index'] ?? $defaultIndex;
        if (!is_string($index) || !isset($item['_id'])) {
            break;
        }
        $id = (string) $item['_id'];
        if ($operation === 'delete') {
            unset($data[$index][$id]);
            continue;
        }
        $source = json_decode($lines[$cursor++]);
        $data[$index][$id] = $operation === 'update' ? $source->doc : $source;
        $indices[$index] ??= $indices[$item['_index']] ?? [];
    }
}

function oracleSchema($properties): array
{
    return [$properties->toRaw(), array_values(array_filter($properties->fieldNames(), function ($name) use ($properties) {
        $field = $properties->get($name);
        return is_object($field) && method_exists($field, 'isFacetDisjunctive') && $field->isFacetDisjunctive();
    }))];
}

function oracleParse(string $action, string $input, $properties, bool $strict, callable $work, ?string $selection = null): mixed
{
    global $case, $parsed, $filterCalls, $sortCalls, $selectionCalls, $limit;
    [$blueprint, $disjunctive] = oracleSchema($properties);
    $row = compact('case', 'action', 'input', 'blueprint', 'disjunctive', 'strict', 'selection');
    if (($GLOBALS['argv'][5] ?? '') === 'search-correctness') {
        $row['blueprint'] = (object) $blueprint;
        $row['path'] = $properties->fullPath();
        $row['nested_path'] = $properties->nestedPath();
    }
    if ($action === 'facet') {
        $row['selection_input'] = $selection === '' ? '' : ($selectionCalls[$selection] ?? null);
    }
    try {
        [$result, $errors] = $work();
        $row['value'] = is_object($result) && method_exists($result, 'toRaw') ? $result->toRaw() : $result;
        $row['errors'] = $errors;
        if ($action === 'filter' || $action === 'facet_filter') {
            $filterCalls[$result] = $row;
        } elseif ($action === 'sort') {
            $sortCalls[serialize($result)] = $row;
        } elseif ($action === 'selection') {
            $selectionCalls[$result] = $input;
        }
        return $result;
    } catch (\Sigmie\Parse\ParseException $error) {
        $row['rejected'] = $error->getMessage();
        throw $error;
    } finally {
        if (isset($case) && strlen($input) < 4096 && preg_match('//u', $input) && ($selection === null || strlen($selection) < 4096) && (($GLOBALS['argv'][5] ?? '') !== 'search-correctness' || $limit === '' || preg_match($limit, $case))) {
            $parsed[hash('sha256', json_encode($row, JSON_THROW_ON_ERROR))] = $row;
        }
    }
}

function oracleRawSearch(string $index, $clause, array $sort, int $size, int $from, $response): void
{
    global $filterCalls, $sortCalls;
    $filter = $clause === null ? null : ($filterCalls[$clause] ?? null);
    $sortRow = $sortCalls[serialize($sort)] ?? null;
    if ($filter === null && $sortRow === null) {
        return;
    }
    oracleSearch(
        $index,
        $filter['blueprint'] ?? $sortRow['blueprint'],
        $filter['disjunctive'] ?? $sortRow['disjunctive'],
        [
            'query' => [], 'fields' => null, 'filters' => $filter['input'] ?? '', 'sort' => $sortRow['input'] ?? '',
            'facets' => '', 'selection' => '', 'size' => $size, 'from' => $from,
            'facet_filter' => $filter['selection'] ?? null,
        ],
        $response,
        [...($filter['errors'] ?? []), ...($sortRow['errors'] ?? [])],
    );
}

function oracleSearch(string $index, array $blueprint, array $disjunctive, array $input, $response, ?array $parserErrors = null): void
{
    global $case, $indices, $data, $limit, $records;
    if (!isset($data[$index]) || strlen(json_encode($input)) > 4096 || count($data[$index]) > 50) {
        return;
    }
    if ($limit !== '' && !preg_match($limit, $case)) {
        return;
    }
    $documents = [];
    foreach ($data[$index] as $id => $source) {
        $documents[] = [(string) $id, $source];
    }
    $row = [
        'case' => $case, 'index' => $indices[$index] ?? [], 'blueprint' => $blueprint,
        'disjunctive' => $disjunctive, 'input' => $input, 'documents' => $documents,
        'hits' => array_column($response->hits(), '_id'), 'total' => $response->total(),
        'facets' => $response->json('facets') ?? [], 'errors' => $parserErrors ?? $response->json('errors') ?? [],
    ];
    foreach ($row['facets'] as $name => &$facet) {
        if (is_array($facet) && isset($facet['histogram']) && count((array) $facet['histogram']) > 1000) {
            $buckets = (array) $facet['histogram'];
            ksort($buckets, SORT_STRING);
            $row['histogram_digest'][$name] = hash('sha256', json_encode((object) $buckets, JSON_THROW_ON_ERROR));
            unset($facet['histogram']);
        }
    }
    unset($facet);
    $key = hash('sha256', json_encode($row, JSON_THROW_ON_ERROR));
    $records[$key] = $row;
}

oracleClass($root.'/src/Base/Http/ElasticsearchConnection.php', fn ($source) => str_replace(
    'return $response;',
    '\\oracleWrite($request, $response); return $response;',
    $source,
));
oracleClass($root.'/src/Testing/TestCase.php', function ($source) use ($port) {
    $source = str_replace(
        '$searchEngine = getenv(\'SEARCH_ENGINE\');',
        '$searchEngine = \'elasticsearch\';',
        $source,
        $engineReplacements,
    );
    $source = str_replace(
        "['http://localhost:9200']",
        "['http://127.0.0.1:$port']",
        $source,
        $endpointReplacements,
    );
    if ($engineReplacements !== 1 || $endpointReplacements !== 1) {
        throw new RuntimeException('The upstream test connection changed. Review its endpoint before running PHPUnit.');
    }
    return $source;
});
oracleClass($root.'/src/Parse/FilterParser.php', function ($source) {
    $source = str_replace(
        'public function parse(string $string): Boolean',
        'public function parse(string $string): Boolean
    {
        return \oracleParse("filter", $string, $this->properties, $this->throwOnError,
            fn () => [$this->oracleOriginalParse($string), $this->errors()]);
    }

    private function oracleOriginalParse(string $string): Boolean',
        $source,
    );
    return str_replace(
        'public function facetFilter(Type $field, string $filterString): Boolean',
        'public function facetFilter(Type $field, string $filterString): Boolean
    {
        return \oracleParse("facet_filter", $filterString, $this->properties, $this->throwOnError,
            fn () => [$this->oracleOriginalFacetFilter($field, $filterString), $this->errors()], $field->fullPath());
    }

    private function oracleOriginalFacetFilter(Type $field, string $filterString): Boolean',
        $source,
    );
});
oracleClass($root.'/src/Parse/SortParser.php', fn ($source) => str_replace(
    'public function parse(string $string): array',
    'public function parse(string $string): array
    {
        return \oracleParse("sort", $string, $this->properties, $this->throwOnError,
            fn () => [$this->oracleOriginalSort($string), $this->errors()]);
    }

    private function oracleOriginalSort(string $string): array',
    $source,
));
oracleClass($root.'/src/Parse/FacetParser.php', function ($source) {
    $source = str_replace(
        'public function parseFilterString(string $filterString): string',
        'public function parseFilterString(string $filterString): string
    {
        return \oracleParse("selection", $filterString, $this->properties, $this->throwOnError,
            fn () => [$this->oracleOriginalSelection($filterString), $this->errors()]);
    }

    private function oracleOriginalSelection(string $filterString): string',
        $source,
    );
    return str_replace(
        <<<'PHP'
public function parse(string $string, string $filterString = ''): Aggs
PHP,
        'public function parse(string $string, string $filterString = ""): Aggs
    {
        return \oracleParse("facet", $string, $this->properties, $this->throwOnError,
            fn () => [$this->oracleOriginalFacet($string, $filterString), $this->errors()], $filterString);
    }

    private function oracleOriginalFacet(string $string, string $filterString): Aggs',
        $source,
    );
});
oracleClass($root.'/src/Query/Search.php', fn ($source) => str_replace(
    'return $this->searchAPICall($this->index, $raw);',
    '$response = $this->searchAPICall($this->index, $raw);
        \oracleRawSearch($this->index, $this->query, $this->sort, (int) $this->size, (int) $this->from, $response);
        return $response;',
    $source,
));
oracleClass($root.'/src/Search/NewSearch.php', fn ($source) => str_replace(
    'return $multi->get()[0];',
    <<<'PHP'
$result = $multi->get()[0];
[$blueprint, $disjunctive] = \oracleSchema($this->properties);
\oracleSearch($this->index, $blueprint, $disjunctive, [
    'query' => array_map(fn ($query) => $query->toArray(), $this->searchContext->queryStrings),
    'fields' => $this->fields,
    'filters' => $this->searchContext->filterString,
    'sort' => $this->searchContext->sortString,
    'facets' => $this->searchContext->facetString,
    'selection' => $this->facetFilterInput,
    'size' => $this->searchContext->size,
    'from' => $this->searchContext->from,
], $result);
return $result;
PHP,
    $source,
));

$records = [];
$parsed = [];
$limit = $argv[4] ?? '';
// Replay the same upstream methods when refreshing the search correctness fixture.
if (($argv[5] ?? '') === 'search-correctness' && $limit === '') {
    $fixture = json_decode(file_get_contents(__DIR__.'/correctness-parsers.json'), true, flags: JSON_THROW_ON_ERROR);
    $cases = array_unique(array_column($fixture['calls'], 'case'));
    $limit = '~\A(?:'.implode('|', array_map(fn (string $id): string => preg_quote($id, '~'), $cases)).')\z~';
}
$result = new TestResult;
$result->addListener(new class implements TestListener {
    use TestListenerDefaultImplementation;

    public function startTest(Test $test): void
    {
        global $case, $indices, $data, $filterCalls, $sortCalls, $selectionCalls;
        $case = (new ReflectionClass($test))->getShortName().'::'.str_replace(' with data set ', '', $test->getName());
        $indices = [];
        $data = [];
        $filterCalls = new WeakMap;
        $sortCalls = [];
        $selectionCalls = [];
    }
});

$suite = new TestSuite;
$classes = ($argv[5] ?? '') === 'search-correctness' ? ['SearchCorrectnessTest'] : ['FilterParserTest','FacetParserTest','SortParserTest','ParserCoverageTest','FacetsTest'];
foreach ($classes as $name) {
    require_once $root.'/tests/'.$name.'.php';
    $suite->addTestSuite('Sigmie\\Tests\\'.$name);
}
$suite->run($result);
foreach ([...$result->errors(), ...$result->failures()] as $failed) {
    $error = $failed->thrownException();
    fwrite(STDERR, $failed->failedTest()->getName().': '.$error->getMessage().PHP_EOL);
}
fwrite(STDERR, sprintf("PHPUnit %d tests, %d failures, %d errors, %d records\n", $result->count(), $result->failureCount(), $result->errorCount(), count($records)));
$schemas = [];
$datasets = [];
$store = static function (array $value, array &$table): string {
    $id = substr(hash('sha256', json_encode($value, JSON_THROW_ON_ERROR)), 0, 16);
    $table[$id] = $value;
    return $id;
};
$schema = static function (array $record) use (&$schemas, $store): array {
    $record['schema'] = $store([
        'blueprint' => $record['blueprint'], 'disjunctive' => $record['disjunctive'],
        ...array_intersect_key($record, ['path' => true, 'nested_path' => true]),
    ], $schemas);
    unset($record['blueprint'], $record['disjunctive'], $record['path'], $record['nested_path']);
    return $record;
};
$rows = [];
foreach ($records as $record) {
    $record = $schema($record);
    $record['dataset'] = $store(['index' => $record['index'], 'documents' => $record['documents']], $datasets);
    unset($record['index'], $record['documents']);
    $rows[] = $record;
}
$calls = array_map($schema, array_values($parsed));
echo json_encode(compact('schemas', 'datasets', 'rows', 'calls'), JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
exit($result->wasSuccessful() ? 0 : 1);
