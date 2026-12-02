<?php

declare(strict_types=1);

$root = isset($argv[1]) ? realpath($argv[1]) : false;
if (!$root || !is_file($root.'/composer.json')) {
    fwrite(STDERR, "Usage: php parity/source.php <path-to-sigmie-php-checkout>\n");
    exit(2);
}

$reference = json_decode(file_get_contents(__DIR__.'/php-source.json'), true, flags: JSON_THROW_ON_ERROR);
exec(
    'git -C '.escapeshellarg($root).' ls-tree -r --name-only '.escapeshellarg($reference['base_revision'])
    .' -- composer.json phpunit.xml src tests',
    $paths,
    $result,
);
if ($result !== 0 || !$paths) {
    throw new RuntimeException('The listed PHP base revision is unavailable in this checkout.');
}

$paths = [...$paths, ...$reference['added_files']];
sort($paths, SORT_STRING);
$digest = hash_init('sha256');
foreach ($paths as $path) {
    if (!is_file($root.'/'.$path)) {
        throw new RuntimeException("The capture source is missing $path.");
    }
    $hash = hash_file('sha256', $root.'/'.$path);
    if ($hash === false) {
        throw new RuntimeException("Cannot hash $path.");
    }
    if (isset($reference['working_copy_files'][$path]) && $reference['working_copy_files'][$path] !== $hash) {
        throw new RuntimeException("$path differs from the PHP source used for parity captures.");
    }
    hash_update($digest, "$path\t$hash\n");
}

if (hash_final($digest) !== $reference['tree_sha256']) {
    throw new RuntimeException('The PHP source tree differs from the parity capture reference.');
}
printf("Verified %d PHP source files against the parity capture reference.\n", count($paths));
