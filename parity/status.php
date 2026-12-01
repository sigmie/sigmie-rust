<?php

declare(strict_types=1);

// Count distinct PHPUnit case IDs, including named and numbered data sets.
$inventory = file(__DIR__.'/phpunit-cases.txt', FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
$cases = array_fill_keys($inventory, 'no mapping');
$rank = ['no mapping' => 0, 'language-specific' => 1, 'partial' => 2, 'mapped' => 3];
$record = static function (string $id, string $state) use (&$cases, $rank): void {
    if (isset($cases[$id]) && $rank[$state] > $rank[$cases[$id]]) {
        $cases[$id] = $state;
    }
};

foreach (glob(__DIR__.'/*/*.tsv') as $path) {
    $rows = file($path, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
    $header = explode("\t", array_shift($rows));
    if ($header[0] !== 'php_case') {
        continue;
    }
    $status = array_search('status', $header, true);
    foreach ($rows as $row) {
        $cells = explode("\t", $row);
        $classification = $status === false ? 'verified' : $cells[$status];
        if (in_array('rust_equivalent', $header, true)) { $classification = 'php-only'; }
        $state = match ($classification) {
            'verified', 'covered', 'mapped' => 'mapped',
            'partial', 'definition-replayed' => 'partial',
            'adapter', 'php-only', 'php-specific' => 'language-specific',
            default => 'no mapping',
        };
        $record($cells[0], $state);
    }
}

$tests = new RecursiveIteratorIterator(new RecursiveDirectoryIterator(dirname(__DIR__).'/tests'));
foreach ($tests as $file) {
    if ($file->getExtension() !== 'rs') {
        continue;
    }
    foreach (file($file->getPathname(), FILE_IGNORE_NEW_LINES) as $line) {
        if (preg_match('/^\s*\/\/ (?:PHP )?(\w+Test::.+)$/', $line, $match)) {
            $record(trim($match[1]), 'mapped');
        }
    }
}

// These two early suites record their case IDs in Markdown.
$class = null;
foreach (file(__DIR__.'/engine/README.md', FILE_IGNORE_NEW_LINES) as $line) {
    if (str_starts_with($line, '#')) {
        $class = preg_match('/^### (\w+Test)$/', $line, $match) ? $match[1] : null;
    } elseif ($class && preg_match('/^- `(\w+)`$/', $line, $match)) {
        $record($class.'::'.$match[1], 'mapped');
    }
}
foreach (file(__DIR__.'/semantic/README.md', FILE_IGNORE_NEW_LINES) as $line) {
    if (preg_match('/^\| `(\w+Test)\.php` \| (.+) \|$/', $line, $match)) {
        preg_match_all('/`(\w+)`/', $match[2], $methods);
        foreach ($methods[1] as $method) {
            $record($match[1].'::'.$method, 'mapped');
        }
    }
}

ksort($cases);
if (($argv[1] ?? '') === '--open') {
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
echo "PHPUnit suite\tmapped\tpartial\tlanguage-specific\tno mapping\tdistinct IDs\n";
foreach ($groups as $class => $counts) {
    echo implode("\t", [$class, $counts['mapped'] ?? 0, $counts['partial'] ?? 0,
        $counts['language-specific'] ?? 0, $counts['no mapping'] ?? 0, array_sum($counts)])."\n";
}
