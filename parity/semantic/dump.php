<?php
// Run: php parity/semantic/dump.php /home/nico/sigmie > parity/semantic/queries.json
declare(strict_types=1);

require $argv[1].'/vendor/autoload.php';

use Sigmie\Base\Drivers\Elasticsearch;
use Sigmie\Base\Drivers\Opensearch;
use Sigmie\Enums\SearchEngineType;
use Sigmie\Mappings\NewProperties;
use Sigmie\Mappings\Types\Embeddings;
use Sigmie\Sigmie;

$es = Sigmie::create('http://127.0.0.1:1');
$props = new NewProperties;
$title = $props->text('title');
$title->semantic('first', 3, 4);
$title->semantic('second', 3, 4);
$props->text('description')->semantic('first', 7, 4)->dotProductSimilarity()->normalizeVector(false);
$props->image('cover')->semantic('clip', 1, 4);
$props->keyword('brand');
$vec = [1.0, 0.0, 0.0, 0.0];
$make = fn () => $es->newSearch('products')->properties($props)->semantic();
$search = $make()->disableKeywordSearch()
    ->filters('brand:book')
    ->semanticScoreMultiplier(0.25)
    ->queryString('', weight: 2, fields: ['title', 'description'], vector: $vec);
$out = [
    'knn_and_exact' => $search->makeSearch()->toRaw(),
    'image' => $make()->queryImage('https://example.com/cover.jpg', vector: $vec, fields: ['cover'])->makeSearch()->toRaw(),
    'unmatched_dimensions' => $make()->disableKeywordSearch()->queryString('', fields: ['title'], vector: [1, 2])->makeSearch()->toRaw(),
    'elasticsearch_mapping' => (new Embeddings($props->get(), new Elasticsearch))->toRaw(),
    'opensearch_knn_and_exact' => Sigmie::create('http://127.0.0.1:1', SearchEngineType::OpenSearch)
        ->newSearch('products')->properties($props)->semantic()->disableKeywordSearch()
        ->filters('brand:book')->semanticScoreMultiplier(0.25)
        ->queryString('', weight: 2, fields: ['title', 'description'], vector: $vec)->makeSearch()->toRaw(),
    'opensearch_mapping' => (new Embeddings($props->get(), new Opensearch))->toRaw(),
];

echo json_encode($out, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
