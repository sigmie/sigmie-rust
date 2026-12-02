<?php
declare(strict_types=1);

require $argv[1].'/vendor/autoload.php';

use Sigmie\Mappings\NewProperties;
use Sigmie\Sigmie;

$sigmie = Sigmie::create('http://127.0.0.1:1');
$out = [];

$p = new NewProperties;
$p->text('name');
$p->text('description');
$p->text('category')->keyword()->makeSortable();
$p->keyword('code');
$p->bool('active');
$p->number('stock')->integer();
$p->number('price')->float();
$p->date('created_at');
$p->category('color');
$out['mappings'] = $p->get()->toRaw();
$made = $sigmie->newIndex('idx')->properties($p)->make();
$out['index_body'] = ['settings' => $made->settings->toRaw(), 'mappings' => $made->mappings->toRaw(new \Sigmie\Base\Drivers\Elasticsearch)];
$made = $sigmie->newIndex('idx')->properties($p)->lowercase()->make();
$analysis = $made->settings->toRaw()['analysis'];
$generated = array_key_first($analysis['filter']);
if (count($analysis['filter']) !== 1 || $analysis['filter'][$generated]['type'] !== 'lowercase') {
    throw new UnexpectedValueException('Expected one generated lowercase filter.');
}
$analysis['filter'] = ['lowercase_fixture' => $analysis['filter'][$generated]];
foreach ($analysis['analyzer'] as &$analyzer) {
    $analyzer['filter'] = array_map(fn (string $name): string => $name === $generated ? 'lowercase_fixture' : $name, $analyzer['filter']);
}
unset($analyzer);
$out['index_body_lowercase_analysis'] = $analysis;

$s = fn () => $sigmie->newSearch('idx')->properties($p);
$out['search_plain'] = $s()->queryString('mickey')->makeSearch()->toRaw();
$out['search_fields_weight'] = $s()->queryString('mickey', weight: 2)->fields(['name'])->retrieve(['name'])->makeSearch()->toRaw();
$out['search_empty'] = $s()->makeSearch()->toRaw();
$out['search_filter_sort'] = $s()->filters('active:true AND stock>=2')->sort('category:desc price:asc')->size(5)->from(1)->makeSearch()->toRaw();
$out['search_facets'] = $s()->facets('color code', 'color:red')->makeSearch()->toRaw();
$out['facet_search'] = $s()->facets('color code', 'color:red')->makeFacetSearch()->toRaw();
$out['search_noresults'] = $s()->noResultsOnEmptySearch()->queryString('')->makeSearch()->toRaw();

use Sigmie\Parse\FilterParser;
use Sigmie\Parse\SortParser;

$q = new NewProperties;
$q->keyword('keyword');
$q->text('text')->keyword();
$q->number('count');
$out['facet_properties'] = $q->get()->toRaw();
$out['search_stats_facets'] = $sigmie->newSearch('idx')->properties($q)->queryString('')->facets('keyword count text')->makeFacetSearch()->toRaw();
$out['search_keyword_only'] = $sigmie->newSearch('idx')->properties($q)->queryString('sport')->makeSearch()->toRaw()['query'];

$filters = [
    'active:true', 'active:false', 'code:abc', "code:'Hello World'", 'code:"x y"', 'stock:5', 'stock>=2', 'stock<10',
    'price>1.5', 'stock:1..10', 'created_at:"2023-01-01".."2023-12-31"', 'created_at>="2023-05-01"',
    'code:[a,b, "c d"]', 'code:*', 'category:abc', 'name:abc', 'unknown:1', '_id:abc', '_id:[a,b]',
    'active:true AND stock>0', 'code:a OR code:b', 'active:true AND NOT stock:0', 'NOT code:a',
    'active:true AND (code:a OR code:b) AND stock>0', 'code:"*x*"', "code:'ab*'", '', 'stock:abc',
    'code:a code:b', 'code:a AND', '(code:a', 'active:true and code:a or code:b', 'NOT (code:a OR code:b)',
    'created_at:2023', 'stock:[1,2]', 'category:[a,b]', 'category:*', 'name:*', 'code:a AND NOT unknown:1',
];
$fp = new FilterParser($p, false);
foreach ($filters as $f) {
    try {
        $out['filters'][$f] = ['query' => $fp->parse($f)->toRaw(), 'errors' => $fp->errors()];
    } catch (Throwable $e) {
        $out['filters'][$f] = ['exception' => $e->getMessage()];
    }
}

use Sigmie\Parse\FacetParser;
$facetCases = [
    ['color code', ''], ['color code', 'color:red'], ['color code', "color:'red' color:'blue' code:x"],
    ['code:5', ''], ['code:5,asc', ''], ['stock code', 'stock>2 code:a'], ['nope code', ''], ['name', ''],
    ['code', 'code:a AND code:b'], ['code', '(code:a)'], ['code active', 'active:true'], ['color', 'NOT color:red'],
];
foreach ($facetCases as [$facets, $filter]) {
    $fp2 = new FacetParser($p, false);
    try {
        $fs = $fp2->parseFilterString($filter);
        $fsErrors = $fp2->errors();
        $aggs = $fp2->parse($facets, $fs);
        $out['facets'][] = ['facets' => $facets, 'filter' => $filter, 'filter_string' => $fs, 'filter_errors' => $fsErrors, 'aggs' => $aggs->toRaw(), 'errors' => $fp2->errors(), 'fields' => $fp2->parsedFields()];
    } catch (Throwable $e) {
        $out['facets'][] = ['facets' => $facets, 'filter' => $filter, 'exception' => $e->getMessage()];
    }
}

$sorts = ['category:desc', 'category:asc price:asc', 'category', '_score', '_score:desc', '_score:asc', '_doc', '_doc:desc', 'name:asc',
    'unknown:asc', 'stock:up', 'price asc', '', 'created_at:desc stock', 'code:asc', 'active:desc'];
$sp = new SortParser($p, false);
foreach ($sorts as $f) {
    try {
        $out['sorts'][$f] = ['sort' => $sp->parse($f), 'errors' => $sp->errors()];
    } catch (Throwable $e) {
        $out['sorts'][$f] = ['exception' => $e->getMessage()];
    }
}

echo json_encode($out, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES), "\n";
