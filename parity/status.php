<?php

declare(strict_types=1);

$mode = $argv[1] ?? '';
if (!in_array($mode, ['', '--open', '--check'], true)) {
    fwrite(STDERR, "Usage: php parity/status.php [--open|--check]\n");
    exit(2);
}

$inventory = file(__DIR__.'/phpunit-cases.txt', FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
$cases = array_fill_keys($inventory, 'no mapping');
$rank = ['no mapping' => 0, 'language-specific' => 1, 'adapter' => 2, 'partial' => 3, 'mapped' => 4];
$references = [];

foreach (glob(__DIR__.'/*/*.tsv') as $path) {
    $rows = file($path, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
    $header = explode("\t", array_shift($rows));
    if ($header[0] !== 'php_case') {
        continue;
    }

    foreach ($rows as $offset => $row) {
        $location = substr($path, strlen(__DIR__) + 1).':'.($offset + 2);
        $cells = explode("\t", $row);
        if (count($cells) !== count($header)) {
            throw new UnexpectedValueException("$location has the wrong number of columns.");
        }
        $entry = array_combine($header, $cells);
        $id = $entry['php_case'];
        if (!isset($cases[$id])) {
            throw new UnexpectedValueException("$location references unknown PHPUnit case $id.");
        }

        $classification = $entry['status'] ?? (isset($entry['rust_equivalent']) ? 'php-only' : 'verified');
        $state = match ($classification) {
            'verified', 'covered', 'mapped' => 'mapped',
            'partial', 'definition-replayed' => 'partial',
            'adapter' => 'adapter',
            'php-only', 'php-specific' => 'language-specific',
            default => throw new UnexpectedValueException("$location has unknown status $classification."),
        };
        $previous = $cases[$id];
        if ($previous !== 'no mapping' && $previous !== $state
            && (in_array($previous, ['adapter', 'language-specific'], true)
                || in_array($state, ['adapter', 'language-specific'], true))) {
            throw new UnexpectedValueException("$location classifies $id as $state, conflicting with $previous.");
        }
        $checks = $entry['rust_test'] ?? $entry['rust_case'] ?? '';
        if (in_array($checks, ['', '-', 'none'], true)) {
            if (!in_array($state, ['adapter', 'language-specific'], true)) {
                throw new UnexpectedValueException("$location requires a runnable Rust check for $id.");
            }
        } else {
            foreach (explode(' + ', $checks) as $check) {
                if (!preg_match('/\A\w+(?:::\w+)+\z/', $check)) {
                    throw new UnexpectedValueException("$location has invalid Rust check $check.");
                }
                $references[$check] ??= $location;
            }
        }
        if ($rank[$state] > $rank[$cases[$id]]) {
            $cases[$id] = $state;
        }
    }
}

if ($mode === '--check') {
    // Let Cargo resolve the test targets and libtest report their registered names.
    $process = proc_open(
        ['cargo', 'test', '--offline', '--tests', '--no-run', '--message-format=json'],
        [STDIN, ['pipe', 'w'], STDERR],
        $pipes,
        dirname(__DIR__),
    );
    if (!is_resource($process)) {
        throw new RuntimeException('Could not start Cargo.');
    }

    $targets = [];
    while (($line = fgets($pipes[1])) !== false) {
        $event = json_decode($line, true, flags: JSON_THROW_ON_ERROR);
        if ($event['reason'] === 'compiler-message') {
            fwrite(STDERR, $event['message']['rendered'] ?? '');
        }
        if ($event['reason'] !== 'compiler-artifact' || empty($event['profile']['test']) || !$event['executable']) {
            continue;
        }
        $target = in_array('test', $event['target']['kind'], true) ? $event['target']['name'] : 'lib';
        $targets[$target] = $event['executable'];
    }
    fclose($pipes[1]);
    if (proc_close($process) !== 0 || !$targets) {
        throw new RuntimeException('Cargo could not build the parity test targets.');
    }

    $registered = [];
    foreach ($targets as $target => $executable) {
        $listing = [];
        exec(escapeshellarg($executable).' --list --format terse', $listing, $result);
        if ($result !== 0) {
            throw new RuntimeException("Could not list tests for $target.");
        }
        foreach ($listing as $line) {
            if (str_ends_with($line, ': test')) {
                $registered[$target.'::'.substr($line, 0, -6)] = true;
            }
        }
    }
    $unknown = array_diff_key($references, $registered);
    foreach ($unknown as $check => $location) {
        fwrite(STDERR, "$location references unknown Rust test $check.\n");
    }
    if ($unknown) {
        exit(1);
    }
    printf("Verified %d distinct Rust test references across %d PHPUnit IDs.\n", count($references), count($cases));
    exit;
}

ksort($cases);
if ($mode === '--open') {
    foreach ($cases as $id => $state) {
        if ($state !== 'mapped') {
            echo "$state\t$id\n";
        }
    }
    exit;
}

$groups = [];
foreach ($cases as $id => $state) {
    $class = explode('::', $id, 2)[0];
    $groups[$class][$state] = ($groups[$class][$state] ?? 0) + 1;
}
$groups['TOTAL'] = array_count_values($cases);
echo "PHPUnit suite\tmapped\tpartial\tadapter\tlanguage-specific\tno mapping\tdistinct IDs\n";
foreach ($groups as $class => $counts) {
    echo implode("\t", [$class, $counts['mapped'] ?? 0, $counts['partial'] ?? 0,
        $counts['adapter'] ?? 0, $counts['language-specific'] ?? 0, $counts['no mapping'] ?? 0, array_sum($counts)])."\n";
}
