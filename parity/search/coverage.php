<?php
declare(strict_types=1);
// Emit the upstream case-to-test ledger or the unverified cases in this domain.
$root = dirname(__DIR__, 2);
$all = file($root.'/parity/phpunit-cases.txt', FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
$cases = [];
foreach ([
    'parsers' => 'upstream_offline_parser_calls',
    'validation' => 'upstream_field_validation',
    'restore' => 'upstream_analysis_restoration',
] as $file => $test) {
    $fixture = json_decode(file_get_contents(__DIR__."/$file.json"), true, flags: JSON_THROW_ON_ERROR);
    foreach ($fixture['records'] ?? $fixture as $row) {
        $cases[$row['case']]['search::'.$test] = true;
    }
}
foreach (json_decode(file_get_contents(__DIR__.'/stored-analysis.json'), true, flags: JSON_THROW_ON_ERROR) as $row) {
    $cases[$row['case']]['search_live::restore_engine_analysis_settings'] = true;
}
foreach (['search', 'search_live'] as $suite) {
    $pending = [];
    foreach (file($root."/tests/$suite.rs", FILE_IGNORE_NEW_LINES) as $line) {
        if (str_starts_with($line, '// PHP ')) {
            $pending[] = substr($line, 7);
        } elseif ($pending && preg_match('/^(?:async )?fn (\w+)\(/', $line, $match)) {
            foreach ($pending as $name) {
                $cases[$name][$suite.'::'.$match[1]] = true;
            }
            $pending = [];
        }
    }
}
foreach (glob(__DIR__.'/*.tsv') as $path) {
    if (basename($path) === 'cases.tsv') {
        continue;
    }
    $rows = file($path, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
    $header = explode("\t", array_shift($rows));
    if ($header === ['php_case', 'reason', 'rust_equivalent']) {
        continue;
    }
    if ($header[0] !== 'php_case' || !in_array($header[1], ['rust_test', 'rust_case'], true)) {
        throw new UnexpectedValueException("Invalid coverage header in $path");
    }
    foreach ($rows as $row) {
        [$case, $test] = explode("\t", $row);
        $cases[$case][$test] = true;
    }
}
$invalid = array_diff(array_keys($cases), $all);
if ($invalid) {
    throw new UnexpectedValueException('Missing PHPUnit IDs: '.implode(', ', $invalid));
}
if (($argv[1] ?? '') === '--open') {
    $families = explode(' ', 'AggregationAddressedTest AggregationTest AnalysisAddressedTest AnalysisTest AutocompletePipelineTest ComboFieldTest FacetParserTest FacetsTest FilterParserTest FromRawTest MapTest MappingsAddressedTest MappingsTest MultiSearchTest ParserCoverageTest QueryAddressedTest QueryTest SearchCorrectnessTest SearchTest SortParserTest SuggestTest TemplateTest TokenFilterTest UnionTermsTest');
    $open = array_filter(array_unique($all), fn ($id) => !isset($cases[$id]) && in_array(explode('::', $id)[0], $families, true));
    sort($open);
    foreach ($open as $id) { echo "$id\n"; }
    exit;
}
ksort($cases);
echo "php_case\trust_test\n";
foreach ($cases as $case => $tests) {
    foreach (array_keys($tests) as $test) { echo "$case\t$test\n"; }
}
