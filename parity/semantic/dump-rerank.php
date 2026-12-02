<?php
declare(strict_types=1);

use Sigmie\Base\Http\ElasticsearchResponse;
use Sigmie\Search\NewRerank;

require $argv[1].'/vendor/autoload.php';

$hitsJson = <<<'JSON'
    [
        {"_id": "aurora", "_source": {
            "title": "Aurora Phone",
            "items": [
                {"part.name": "Ada", "part.author": {"team": "search", "name": "Ada"}},
                {"part.name": "Grace", "part": {"author": {"team": "docs", "name": "Grace"}}}
            ],
            "known": null,
            "0": "zero",
            "tag2": "yes",
            "2026-2-1": "2026-02-01",
            "details": {
                "text": ["plain", "O'Neil", "a'\"b", "x:\ny", "café", "a\u00a0b", "a\u0000b", "a\u001fb", "", "0xA_F", "1_2", "0o77", " 01 ", "...", "-tag", "0b010"],
                "escapes": ["\u0007\b\t\n\u000b\f\r\u001b\u007f", "\u0085\u00a0\u2028\u2029", "\\\"\n", "a\u180eb"],
                "numbers": [true, false, 42, -2, 1.0, -0.0, 0.0001, 1e-5, 1e14, 1.234567890123456, 9223372036854775808],
                "lists": [["first", "second"], [], {}, {"0": "item", "1": "other"}, {"1": "item", "0": "other"}],
                "odd-keys": {"12": "integer", "012": "string", "true": "keyword", "name: value": "punctuation"}
            }
        }},
        {"_id": "numeric", "_source": {"0": "first", "1": "second"}},
        {"_id": "empty", "_source": {}},
        {"_id": "missing"}
    ]
JSON;

$response = new ElasticsearchResponse(200, [], '{"hits":{"hits":'.$hitsJson.'}}');
$hits = $response->json('hits.hits');
$cases = [];
foreach ([
    [],
    ['items.part.author', 'title', 'known', 'items.part.name', 'items.part.author.name', '0', 'missing', 'title'],
    ['0'],
    ['missing'],
] as $fields) {
    $cases[] = ['fields' => $fields, 'documents' => NewRerank::documentPayloads($hits, $fields)];
}

$casesJson = json_encode($cases, JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR);
echo "{\n    \"hits\": ", ltrim($hitsJson), ",\n    \"cases\": ", str_replace("\n", "\n    ", $casesJson), "\n}\n";
