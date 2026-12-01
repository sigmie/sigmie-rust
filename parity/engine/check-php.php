<?php

declare(strict_types=1);

// Run the upstream engine suites against a disposable Elasticsearch container.
// The upstream checkout stays read-only.
use PHPUnit\Framework\Test;
use PHPUnit\Framework\TestListener;
use PHPUnit\Framework\TestListenerDefaultImplementation;
use PHPUnit\Framework\TestResult;
use PHPUnit\Framework\TestSuite;

$root = realpath($argv[1] ?? '');
$container = $argv[2] ?? '';
if (!$root || !preg_match('/\Asigmie-rust-engine-oracle-[a-zA-Z0-9-]+\z/', $container)) {
    throw new InvalidArgumentException('Pass the upstream checkout and disposable engine oracle container name.');
}
$binding = trim((string) shell_exec('docker port '.escapeshellarg($container).' 9200/tcp'));
if (!preg_match('/\A127\.0\.0\.1:(\d+)\z/', $binding, $endpoint)) {
    throw new InvalidArgumentException('The oracle container must expose Elasticsearch on loopback.');
}

require $root.'/vendor/autoload.php';

$definitions = [];
function recordEngineIndexDefinition($request, $response): void
{
    global $case, $definitions;
    if (!isset($case)
        || !preg_match('/\AIndex(Builder|Addressed|Update)Test::/', $case)
        || $request->getMethod() !== 'PUT'
        || !preg_match('~\A/[^/_][^/]*\z~', $request->getUri()->getPath())
        || $response->json('acknowledged') !== true) {
        return;
    }

    $raw = json_decode((string) $request->getBody());
    if (!is_object($raw) || !is_object($raw->settings ?? null) || !is_object($raw->mappings ?? null)) {
        return;
    }
    $row = ['case' => $case, 'settings' => $raw->settings, 'mappings' => $raw->mappings];
    $definitions[hash('sha256', json_encode($row, JSON_THROW_ON_ERROR))] = $row;
}

$connection = file_get_contents($root.'/src/Base/Http/ElasticsearchConnection.php');
$connection = str_replace(
    'return $response;',
    '\\recordEngineIndexDefinition($request, $response); return $response;',
    $connection,
);
eval(substr($connection, 5));

$testCase = file_get_contents($root.'/src/Testing/TestCase.php');
$testCase = str_replace(
    '$searchEngine = getenv(\'SEARCH_ENGINE\');',
    '$searchEngine = \'elasticsearch\';',
    $testCase,
    $engineReplacements,
);
$testCase = str_replace(
    "['http://localhost:9200']",
    "['http://127.0.0.1:$endpoint[1]']",
    $testCase,
    $endpointReplacements,
);
if ($engineReplacements !== 1 || $endpointReplacements !== 1) {
    throw new RuntimeException('The upstream test connection changed. Review its endpoint before running PHPUnit.');
}
eval(substr($testCase, 5));

$suite = new TestSuite;
foreach (['HttpAddressedTest','HttpTest','IndexActionsTest','IndexAddressedTest','IndexBuilderTest','IndexUpdateTest','PitSortPlannerTest'] as $name) {
    require_once $root.'/tests/'.$name.'.php';
    $suite->addTestSuite('Sigmie\\Tests\\'.$name);
}
$result = new TestResult;
$result->addListener(new class implements TestListener {
    use TestListenerDefaultImplementation;

    public function startTest(Test $test): void
    {
        global $case;
        $case = (new ReflectionClass($test))->getShortName().'::'.str_replace(' with data set ', '', $test->getName());
    }
});
$suite->run($result);
foreach ([...$result->errors(), ...$result->failures()] as $failed) {
    $error = $failed->thrownException();
    fwrite(STDERR, $failed->failedTest()->getName().': '.$error->getMessage().PHP_EOL);
}
printf("PHPUnit %d tests, %d failures, %d errors, %d skipped\n", $result->count(), $result->failureCount(), $result->errorCount(), $result->skippedCount());
if ($result->wasSuccessful() && isset($argv[3])) {
    $output = fopen($argv[3], 'wb');
    foreach ($definitions as $definition) {
        fwrite($output, json_encode($definition, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR)."\n");
    }
    fclose($output);
}
exit($result->wasSuccessful() ? 0 : 1);
