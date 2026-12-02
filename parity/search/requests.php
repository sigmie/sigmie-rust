<?php
declare(strict_types=1);
// Offline requests from actual Sigmie builders. No index or connection is opened.
require $argv[1].'/vendor/autoload.php';
use Sigmie\Sigmie;
use Sigmie\Mappings\NewProperties;
use Sigmie\Parse\FacetParser;
use Sigmie\Index\Analysis\TokenFilter\TokenFilter;
$p = new NewProperties;
$types = ['boost','id','path','tags','html','name','email','title','category','shortText','longText','searchableNumber','address','caseSensitiveKeyword','datetime','price','completion','searchAsYouType','range','geoPoint','bool','image'];
foreach ($types as $kind) { $p->$kind($kind); }
$s = Sigmie::create('http://127.0.0.1:1');
$props = $p->get();
$search = $s->newSearch('idx')->properties($p);
$out = ['mappings'=>$props->toRaw(), 'queries'=>[]];
foreach ($types as $kind) {
    $out['queries'][$kind] = (clone $search)->fields([$kind])->queryString('Hello World')->makeSearch()->toRaw()['query'];
}
$p = new NewProperties;
$p->keyword('brand');
$p->nested('orders', function($p) {
    $p->keyword('status');
    $p->nested('items', function($p) {
        $p->keyword('color')->facetDisjunctive();
        $p->integer('qty');
    });
});
foreach ([
    ['orders.items.color', ''],
    ['orders.items.color', 'orders.items.color:red'],
    ['orders.items.color', 'NOT orders.items.color:red'],
    ['orders.items.color', 'brand:nike orders.status:open orders.items.qty:1'],
    ['orders.items.color brand', 'orders:{ status:open AND items:{ qty:1 } }'],
    ['brand orders.items.color', 'orders:{items:{orders.items.color:red}} orders.items.color:blue'],
    ['brand orders.items.color', 'orders.items.color:red orders.items.color:blue NOT orders.items.color:green'],
] as [$facets,$selection]) {
    $fp=new FacetParser($p,false);
    $parsed=$fp->parseFilterString($selection);
    $row=['facets'=>$facets,'selection'=>$selection,'parsed'=>$parsed,'errors'=>$fp->errors(),'aggs'=>$fp->parse($facets,$parsed)->toRaw()];
    $out['nested'][]=$row;
}
$out['language_filters'] = [];
foreach (['English', 'German', 'Greek'] as $language) {
    foreach (glob($argv[1]."/src/Languages/$language/Filter/*.php") as $file) {
        $class = 'Sigmie\\Languages\\'.$language.'\\Filter\\'.basename($file, '.php');
        if (is_subclass_of($class, TokenFilter::class)) {
            $out['language_filters'] += (new $class)->toRaw();
        }
    }
}
echo json_encode($out, JSON_UNESCAPED_UNICODE|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR), "\n";
