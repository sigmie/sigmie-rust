<?php

declare(strict_types=1);

use PhpParser\Node;
use PhpParser\NodeTraverser;
use PhpParser\NodeVisitorAbstract;
use PhpParser\ParserFactory;
use PhpParser\PrettyPrinter\Standard;
use Sigmie\Analytics\AnalyticsRequest;
use Sigmie\Tests\AnalyticsRequestTest;

require $argv[1].'/vendor/autoload.php';

function emit(array $row): void
{
    echo json_encode($row, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_PRESERVE_ZERO_FRACTION | JSON_THROW_ON_ERROR), "\n";
}

function jsonInputIssue(mixed $value): ?string
{
    if (is_float($value) && ! is_finite($value)) {
        return 'JSON cannot represent native PHP non-finite floats';
    }

    if (is_array($value)) {
        foreach ($value as $item) {
            $issue = jsonInputIssue($item);
            if ($issue !== null) {
                return $issue;
            }
        }
    }

    return null;
}

function captureRequest(array $input): AnalyticsRequest
{
    global $case;

    $row = ['case' => $case];
    $issue = jsonInputIssue($input);
    if ($issue === null) {
        $row['input'] = array_map(fn (int|string $key, mixed $value): array => [(string) $key, $value], array_keys($input), $input);
    } else {
        $row['php_only'] = $issue;
    }

    try {
        $request = AnalyticsRequest::fromArray($input);
    } catch (InvalidArgumentException $exception) {
        // JSON objects do not carry the distinction between PHP arrays and stdClass.
        if ($case === 'AnalyticsRequestTest::it_rejects_invalid_request_contracts#12') {
            $row['portable_error'] = 'Each grouped_metrics metric needs a key and valid metric.';
        } elseif ($case === 'AnalyticsRequestTest::it_rejects_invalid_request_contracts#14') {
            $row['portable_error'] = 'Analytics argument [fields] must be a list.';
        }
        emit([...$row, 'error' => $exception->getMessage()]);
        throw $exception;
    }

    emit([...$row, 'normalized' => $request->toArray(), 'fingerprint' => $request->fingerprint()]);

    return $request;
}

emit([
    'keys' => AnalyticsRequest::KEYS,
    'widgets' => AnalyticsRequest::WIDGETS,
    'interval_pattern' => AnalyticsRequest::INTERVAL_PATTERN,
]);

// Instrument the upstream tests in memory. This runs only request-contract cases.
$visitor = new class extends NodeVisitorAbstract
{
    public function leaveNode(Node $node): ?Node
    {
        if ($node instanceof Node\Expr\StaticCall
            && $node->class instanceof Node\Name
            && $node->class->toString() === 'AnalyticsRequest'
            && $node->name instanceof Node\Identifier
            && $node->name->toString() === 'fromArray') {
            return new Node\Expr\FuncCall(new Node\Name\FullyQualified('captureRequest'), $node->args);
        }

        return null;
    }
};

$file = $argv[1].'/tests/AnalyticsRequestTest.php';
$parser = (new ParserFactory)->createForHostVersion();
$tree = (new NodeTraverser($visitor))->traverse($parser->parse(file_get_contents($file)));
eval((new Standard)->prettyPrint($tree));

$testClass = new ReflectionClass(AnalyticsRequestTest::class);
foreach ($testClass->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
    $name = $method->getName();
    if ($method->getDeclaringClass()->getName() !== AnalyticsRequestTest::class
        || (! str_starts_with($name, 'test_') && ! str_contains($method->getDocComment() ?: '', '@test'))) {
        continue;
    }

    if ($name === 'it_rejects_invalid_request_contracts') {
        foreach (AnalyticsRequestTest::invalidRequests() as $index => $arguments) {
            $case = "AnalyticsRequestTest::{$name}#{$index}";
            try {
                (new AnalyticsRequestTest($name))->$name(...$arguments);
            } catch (InvalidArgumentException $exception) {
                if (! str_contains($exception->getMessage(), $arguments[1])) {
                    throw $exception;
                }
            }
        }

        continue;
    }

    $case = "AnalyticsRequestTest::{$name}";
    try {
        (new AnalyticsRequestTest($name))->$name();
    } catch (InvalidArgumentException) {
        // The rejected request was already captured.
    }
}

$base = ['widget' => 'table', 'date_field' => 'date'];
$widgets = [
    'kpi' => ['metric' => 'count'],
    'kpi_delta' => ['metric' => 'max', 'field' => 'amount'],
    'trend' => ['metric' => 'count', 'interval' => '001ms'],
    'cumulative' => ['metric' => 'sum', 'field' => 'amount'],
    'grouped_trend' => ['metric' => 'count', 'group_by' => 'category'],
    'breakdown' => ['metric' => 'count', 'group_by' => 'category'],
    'multi_breakdown' => ['metric' => 'count', 'group_by_fields' => ['category', 'category']],
    'union_breakdown' => ['metric' => 'count', 'group_by_fields' => 'category,brand'],
    'distribution' => ['field' => 'amount', 'bucket_size' => 1],
    'histogram_metric' => ['metric' => 'count', 'bucket_field' => 'amount', 'bucket_size' => 1],
    'grouped_metrics' => ['group_by' => 'category', 'metrics' => [['key' => 'total', 'metric' => 'count']], 'sort_metric' => 'count'],
    'percentiles' => ['field' => 'amount', 'percents' => ' +.5, 1.e2, -1e-9999 '],
    'stats' => ['field' => 'amount'],
    'table' => ['hit_fields' => ['id', 'amount'], 'hit_limit' => 100],
    'funnel' => ['steps' => [['label' => 'viewed', 'filter' => 'event:view']]],
    'heatmap' => ['row_field' => 'category', 'col_field' => 'status'],
    'retention' => ['cohort_field' => 'cohort', 'id_field' => 'user'],
    'geo' => ['field' => 'location', 'precision' => 12],
];
foreach ($widgets as $widget => $arguments) {
    $case = "contract:widget:{$widget}";
    captureRequest([...$base, 'widget' => $widget, ...$arguments]);
    foreach (array_keys($arguments) as $key) {
        $case = "contract:widget:{$widget}:without:{$key}";
        $without = $arguments;
        unset($without[$key]);
        try {
            captureRequest([...$base, 'widget' => $widget, ...$without]);
        } catch (InvalidArgumentException) {
            // The rejected request was already captured.
        }
    }
}

$extra = [
    'fingerprint-escaped-strings' => ['date_field' => 'événement/東京', 'filters' => "url:\"/α\" 😀\r\n\x01\x7f", 'steps' => [['filter' => "url:/α\t😀", 'label' => ' 開始 ']]],
    'float-forms' => ['filters' => 1.2345678901234567, 'hit_filters' => 1e14, 'fields' => [1e-5, 1e16, 1e17, -0.0, true, false, 5e-324]],
    'float-shortest-tie' => ['fields' => [1441770037517112.25, -1441770037517112.25]],
    'wide-aliases' => ['bucket_aliases' => '[{"values":[-9223372036854775809,123456789012345678901234567890,-0,-0.0,1.0,2.50,1e-5],"label":"large"}]'],
    'aliased-nonfinite' => ['bucket_aliases' => '[{"label":"large","values":[1e999]}]'],
    'aliased-nested-object' => ['bucket_aliases' => '[{"label":"large","values":{"0":"a"}}]'],
    'invalid-utf16' => ['bucket_aliases' => '[{"label":"\ud800","values":[1]}]'],
    'alias-array-constants' => ['bucket_aliases_only' => false, 'bucket_aliases' => []],
    'nonempty-unknown-before-normalization' => ['z_unknown' => null, 'limit' => true, 'a_unknown' => ''],
    'normalization-input-order' => ['from' => 'bad', 'limit' => true],
    'integer-output-boundaries' => ['min_count' => '9223372036854775807', 'timezone_offset' => '-0', 'include_hits' => false],
    'integer-string-leading-zero' => ['limit' => '01'],
    'integer-string-plus' => ['limit' => '+1'],
    'integer-string-overflow' => ['min_count' => '9223372036854775808'],
    'integer-float-overflow' => ['min_count' => 9223372036854775808.0],
    'invalid-bucket-aliases-only' => ['bucket_aliases_only' => 2],
    'invalid-include-hits' => ['include_hits' => -1],
    'invalid-timezone-offset' => ['timezone_offset' => 841],
    'invalid-hit-limit' => ['hit_limit' => 0],
    'invalid-precision' => ['precision' => 13],
    'valid-timezone-offset' => ['timezone_offset' => '-840'],
    'csv-empty-present' => ['fields' => ' ,　,', 'hit_fields' => false],
    'csv-split-native-values-for-validation' => ['widget' => 'union_breakdown', 'metric' => 'count', 'group_by_fields' => ['brand,category']],
    'csv-non-finite-percentile' => ['percents' => '1e1000'],
    'csv-underscored-percentile' => ['percents' => '1_0'],
    'window-reversed' => ['from' => '2024-12-01', 'to' => '2024-01-01'],
    'window-offset-max' => ['to' => '0000-02-29T23:59:59.123456789-18:00'],
    'window-offset-too-high' => ['to' => '2024-02-29T12:00:00+18:01'],
    'window-leap-second' => ['from' => '2024-02-29T23:59:60Z'],
    'window-hour-overflow' => ['from' => '2024-02-29T24:00:00Z'],
    'window-lowercase' => ['from' => '2024-02-29t23:59:59z'],
    'window-missing-offset' => ['from' => '2024-02-29T23:59:59'],
    'window-precision-overflow' => ['from' => '2024-02-29T23:59:59.1234567890Z'],
    'fixed-interval-not-lowercased' => ['interval' => '1H'],
    'fixed-interval-unbounded-digits' => ['interval' => '9999999999999999999999999999999d'],
];

foreach ($extra as $name => $arguments) {
    $case = 'contract:'.$name;
    try {
        captureRequest([...$base, ...$arguments]);
    } catch (InvalidArgumentException) {
        // The rejected request was already captured.
    }
}
