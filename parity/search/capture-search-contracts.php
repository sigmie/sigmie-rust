<?php

declare(strict_types=1);

use PHPUnit\Framework\Test;
use PHPUnit\Framework\TestListener;
use PHPUnit\Framework\TestListenerDefaultImplementation;
use PHPUnit\Framework\TestResult;
use PHPUnit\Framework\TestSuite;

$root = realpath($argv[1] ?? '');
$container = $argv[2] ?? '';
if (!$root || !preg_match('/\Asigmie-rust-search-oracle-[a-zA-Z0-9-]+\z/', $container)) {
    throw new InvalidArgumentException('Pass the upstream checkout and the disposable search oracle container name.');
}
$binding = trim((string) shell_exec('docker port '.escapeshellarg($container).' 9200/tcp'));
if (!preg_match('/\A127\.0\.0\.1:(\d+)\z/', $binding, $match)) {
    throw new InvalidArgumentException('The oracle must publish one local port.');
}
$endpoint='http://'.$binding;
require $root.'/vendor/autoload.php';

function compiledCapture($builder, array $state, $result, array $raw, bool $request=false): void {
    global $case, $endpoint, $rows;
    if ((!$request && !isset($raw['lazy']) && !isset($raw['direct']) && !$result instanceof \Sigmie\Search\Formatters\SigmieSearchResponse) || $state['semanticSearch']) {return;}
    $index = $state['index'];
    $ctx = $builder->searchContext;
    $mapping=$state['properties']->toRaw();
    $input = ['engine'=>get_class($builder->elasticsearchConnection->driver()),'field_names'=>$state['properties']->fieldNames(true),'autocompletion'=>$state['autocompletion'],'scope'=>($state['properties']->name()===\Sigmie\Mappings\Properties::ROOT_NAME?null:$state['properties']->name()),'schema'=>(object)$mapping,'order'=>array_map('strval',array_keys($mapping)),'fields'=>$state['fields'],
        'queries'=>array_map(fn($q)=>$q->toArray(),$ctx->queryStrings),'filters'=>$ctx->filterString,
        'sort'=>$ctx->sortString,'facets'=>$ctx->facetString,'selection'=>$state['facetFilterInput'],'offset'=>$ctx->from,
        'after'=>$ctx->searchAfter,'size'=>$ctx->size,'min_score'=>$state['minScore'],'weights'=>(object)$state['weight'],
        'highlight'=>array_values($state['highlight']),'tags'=>$ctx->highlightTags,'retrieve'=>$state['retrieve'],'except'=>array_values($state['except']),
        'collapse'=>$ctx->collapseField,'top'=>$state['collapseTop'],'autocomplete'=>$ctx->autocompletePrefixStrings[0]??null,
        'autocomplete_size'=>$state['autocompleteSize'],'autocomplete_fuzzy'=>[$state['autocompleteFuzzyMinLength'],$state['autocompleteFuzzyPrefixLength']],
        'typo_fields'=>$state['typoTolerantAttributes'],'typo_limits'=>[$state['minCharsForOneTypo'],$state['minCharsForTwoTypo']],
        'retrieve_embeddings'=>$state['retrieveEmbeddingsField'],'text_multiplier'=>$state['textScoreMultiplier'],'no_empty'=>$state['noResultsOnEmptySearch'],'no_keyword'=>$state['noKeywordSearch'],
        'inner'=>(new ReflectionProperty($ctx->innerHits,'requests'))->getValue($ctx->innerHits),
        'aggs'=>(object)$state['aggregations']->toRaw(),'clauses'=>array_map(fn($q)=>$q->toRaw(),$state['filterQueries'])];
    foreach ($state['properties']->fieldNames() as $name) {
        $field=$state['properties']->get((string)$name);
        if (is_callable([$field,'isFacetDisjunctive']) && $field->isFacetDisjunctive()) {$input['disjunctive'][]=$name;}
        if (!($field->hasQueriesCallback??false)) {continue;}
        foreach ($ctx->queryStrings as $query) {
            $input['custom'][$name][$query->text()]=array_map(fn($q)=>$q->toRaw(),$field->queriesFromCallback($query->text()));
        }
    }
    if ($request) {
        if (str_starts_with($case,'SearchTest::')) {
            $GLOBALS['builtSearches'][$result]=[$builder,$state];
            return;
        }
        $row=['case'=>$case,'input'=>$input,'request'=>$result->toRaw()];
        if (strlen(json_encode($row, JSON_THROW_ON_ERROR))<100000) {$rows[hash('sha256',serialize($row))]=$row;}
        return;
    }
    $response = isset($raw['lazy']) ? ['hits'=>$result] : (isset($raw['direct']) ? $result->get() : $result->json());
    if (!is_array($response)) {return;}
    $row=['case'=>$case,'input'=>$input,'expected'=>$response,'raw'=>$raw[0]??[],'facet_raw'=>$raw[1]??null];
    if (isset($raw['direct'])) {
        $row['direct']=$raw['direct'];
        unset($row['raw'],$row['facet_raw']);
    }
    if (isset($raw['lazy'])) {
        if (!str_starts_with($case,'SearchTest::')) {return;}
        $row['chunk']=$state['pitIterationChunkSize'];
        unset($row['raw'],$row['facet_raw']);
    }
    if (str_starts_with($case,'SearchTest::')) {
        // Read only the single index created by the current upstream test.
        if (!preg_match('/\A[\w.-]+\z/D',$index)) {return;}
        $definition=json_decode((string)@file_get_contents($endpoint.'/'.rawurlencode($index)),true);
        if (!$definition || count($definition)!==1) {return;}
        $definition=reset($definition);
        $docs=json_decode((string)@file_get_contents($endpoint.'/'.rawurlencode($index).'/_search?size=201&sort=_doc'),true);
        if (!isset($docs['hits']['hits']) || count($docs['hits']['hits'])>200) {return;}
        $settings=$definition['settings']['index'];
        $config=array_intersect_key($settings,array_flip(['analysis','number_of_shards','max_ngram_diff','max_shingle_diff','similarity','sort','highlight']));
        $row['dataset']=['settings'=>(object)$config,'mapping'=>(object)$definition['mappings'],'docs'=>array_map(fn($d)=>[$d['_id'],(object)($d['_source']??[])],$docs['hits']['hits'])];
    }
    if (strlen(json_encode($row, JSON_THROW_ON_ERROR))<250000) {$rows[]=$row;}
}

$testcase=file_get_contents($root.'/src/Testing/TestCase.php');
$testcase=str_replace("['http://localhost:9200']",var_export([$endpoint],true),$testcase,$count);
if (!$count) {throw new RuntimeException('Oracle endpoint substitution failed.');}
$testcase=str_replace("getenv('SEARCH_ENGINE')","'elasticsearch'",$testcase);
eval(substr($testcase,5));

$parser=file_get_contents($root.'/src/Parse/InputParser.php');
$parser=str_replace('return $parts;', '$GLOBALS["rows"][]=["case"=>$GLOBALS["case"],"parse_input"=>$string,"parts"=>$parts]; return $parts;', $parser);
eval(substr($parser,5));
$builtSearches=new WeakMap;
function captureDirect($query,$response) {
    $desired=['multi_lang_search','field_scoped_query_string','name_two_words_search_test','search_promises_test',
        'make_facet_search_returns_filtered_elasticsearch_aggregations','standalone_facet_search_uses_the_configured_query'];
    if (isset($GLOBALS['builtSearches'][$query]) && in_array(substr($GLOBALS['case'],strlen('SearchTest::')),$desired,true)) {
        [$builder,$state]=$GLOBALS['builtSearches'][$query];
        $facet=(int)$query->toRaw()['size']===0;
        compiledCapture($builder,$state,$response,['direct'=>$facet?'facet':'query']);
    }
    return $response;
}
$query=file_get_contents($root.'/src/Query/Search.php');
$query=str_replace('return $this->searchAPICall($this->index, $raw);','return \captureDirect($this,$this->searchAPICall($this->index,$raw));',$query);
$query=str_replace('=> $this->typedResponse($request, $response, SearchResponse::class),','=> \captureDirect($this,$this->typedResponse($request,$response,SearchResponse::class)),',$query);
eval(substr($query,5));
$innerSchemas=new WeakMap;
$inner=file_get_contents($root.'/src/Search/InnerHits.php');
$inner=str_replace('$this->paths = [];','$GLOBALS["innerSchemas"][$this] = $properties->toRaw(); $this->paths = [];',$inner);
$inner=str_replace('public function matches(array $innerHits): array',
    'public function matches(array $innerHits): array {
        $matches=$this->oracleMatches($innerHits);
        $case=$GLOBALS["case"];
        if (str_starts_with($case,"SearchCorrectnessTest::") && isset($GLOBALS["innerSchemas"][$this]) && $this->requested()) {
            $row=["case"=>$case,"inner"=>["schema"=>(object)$GLOBALS["innerSchemas"][$this],"requests"=>$this->requests,"names"=>(object)$this->clauses,"raw"=>(object)$innerHits,"matches"=>(object)$matches]];
            $GLOBALS["rows"][hash("sha256",serialize($row))]=$row;
        }
        return $matches;
    }
    private function oracleMatches(array $innerHits): array',$inner);
eval(substr($inner,5));
$search=file_get_contents($root.'/src/Search/NewSearch.php');
$search=str_replace('return $this->formatRespones($response, $facetsResponse, $httpCode);',
    '$formatted=$this->formatRespones($response,$facetsResponse,$httpCode); \compiledCapture($this,get_object_vars($this),$formatted,$responses); return $formatted;',$search,$count);
if ($count!==1) {throw new RuntimeException('Oracle formatting hook missing.');}
$search=str_replace('$this->handleSearchAfter($search);','$this->handleSearchAfter($search); \compiledCapture($this,get_object_vars($this),$search,[],true);',$search);
$search=str_replace('protected function iterateHits(): Generator',
    'protected function iterateHits(): Generator {
        $items=[];
        foreach ($this->oracleIterate() as $hit) {
            $items[]=$hit->toArray();
            yield $hit;
        }
        \compiledCapture($this,get_object_vars($this),$items,["lazy"=>true]);
    }
    protected function oracleIterate(): Generator',$search);
eval(substr($search,5));
// Keep generated engine IDs and request timings out of versioned snapshots.
function stableRecord(array $row): array {
    $ids=[];
    foreach ($row['dataset']['docs']??[] as $i=>[$id]) {
        if (preg_match('/^[A-Za-z0-9_-]{20}$/D',$id)) {$ids[$id]='fixture-document-'.$i;}
    }
    foreach ($row['dataset']['docs']??[] as $i=>[$id]) {
        if (isset($ids[$id])) {$row['dataset']['docs'][$i][0]=$ids[$id];}
    }
    $normalize = static function (&$value) use (&$normalize,$ids): void {
        if (!is_array($value)) {return;}
        foreach ($value as $key=>&$item) {
            if ($key==='_index') {$item='fixture-index';}
            elseif ($key==='_id' && is_string($item) && isset($ids[$item])) {$item=$ids[$item];}
            elseif (($key==='took'||$key==='processing_time_ms') && is_numeric($item)) {$item=0;}
            elseif ($key!=='_source') {$normalize($item);}
        }
    };
    foreach (['expected','raw','facet_raw'] as $key) {
        if (isset($row[$key])) {$normalize($row[$key]);}
    }
    return $row;
}
$records=[];
$rows=[];
$suite=new TestSuite;
foreach (['SearchTest','SearchCorrectnessTest'] as $name) {
    require_once $root.'/tests/'.$name.'.php';
    $suite->addTestSuite('Sigmie\\Tests\\'.$name);
}
$result=new TestResult;
$result->addListener(new class implements TestListener {
    use TestListenerDefaultImplementation;
    public function startTest(Test $test):void {
        global $case,$rows;
        $case=(new ReflectionClass($test))->getShortName().'::'.str_replace(' with data set ','',$test->getName());
        $rows=[];
    }
    public function endTest(Test $test,float $time):void {
        global $rows,$records;
        foreach ($rows as $row) {$records[]=stableRecord($row);}
    }
});
$suite->run($result);
foreach ([...$result->errors(),...$result->failures()] as $failed) {fwrite(STDERR,$failed->failedTest()->getName().': '.$failed->thrownException()->getMessage().PHP_EOL);}
fwrite(STDERR,"PHPUnit ran ".$result->count()." tests\n");

if (!$result->wasSuccessful()) {exit(1);}
$tables=['inputs'=>[],'datasets'=>[]];
$reference=static function ($value,string $table) use (&$tables): string {
    $id=substr(hash('sha256',json_encode($value,JSON_THROW_ON_ERROR)),0,16);
    $tables[$table][$id]=$value;
    return $id;
};
foreach ($records as &$record) {
    if (isset($record['input'])) {$record['input']=$reference($record['input'],'inputs');}
    if (isset($record['dataset'])) {$record['dataset']=$reference($record['dataset'],'datasets');}
}
unset($record);
foreach ([$tables,...$records] as $entry) {
    echo json_encode($entry,JSON_UNESCAPED_UNICODE|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR),"\n";
}
