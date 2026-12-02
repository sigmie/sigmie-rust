<?php

declare(strict_types=1);

use Sigmie\Search\NewContextComposer;

$upstream = $argv[1] ?? __DIR__.'/../../../sigmie';
require $upstream.'/vendor/autoload.php';

$source = [
    'title' => 'Café / 📚',
    'sections' => [['path' => '/guide/α', 'heading' => 'Über', 'rank' => 3.0]],
    'score' => -0.0,
    'whole' => 1e17,
    'separator' => "\u{2028}",
    'café/α' => null,
];
$cases = [];
foreach ([
    [$source, []],
    [$source, ['café/α', 'sections.path', 'title', 'missing', 'whole']],
    [$source, ['missing']],
    [new stdClass, []],
    [['first', 'second'], []],
    [null, []],
    ['scalar', []],
] as [$fields, $selection]) {
    $cases[] = [
        'source' => $fields,
        'fields' => $selection,
        'context' => (new NewContextComposer)->fields($selection)->compose([['_source' => $fields]]),
    ];
}

echo json_encode($cases, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES
    | JSON_PRESERVE_ZERO_FRACTION | JSON_THROW_ON_ERROR), PHP_EOL;
