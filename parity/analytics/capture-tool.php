<?php
declare(strict_types=1);

use Sigmie\Analytics\AnalyticsRequest;
use Sigmie\AI\SigmieAnalyticsTool;
use Sigmie\Base\Drivers\Elasticsearch;
use Sigmie\Base\Drivers\Opensearch;
use Sigmie\Base\Http\ElasticsearchConnection;
use Sigmie\Http\JSONClient;
use Sigmie\Sigmie;
use Sigmie\SigmieIndex;
use Sigmie\Tests\SigmieAnalyticsToolTest;
use Laravel\Ai\Tools\Request;

require $argv[1].'/vendor/autoload.php';
require $argv[1].'/tests/Stubs/LaravelAiStubs.php';
$endpoint = $argv[2] ?? 'http://localhost:9277';
$driver = getenv('SIGMIE_TEST_ENGINE') === 'opensearch' ? new Opensearch : new Elasticsearch;
$sigmie = new Sigmie(new ElasticsearchConnection(JSONClient::create([$endpoint]), $driver));
$prefix = 'sigmie-tool-oracle-'.bin2hex(random_bytes(6)).'-';
$owned = [];
$docs = [];
function emitTool(array $r): void {
    echo json_encode(['case'=>$GLOBALS['case'], ...$r], JSON_THROW_ON_ERROR|JSON_UNESCAPED_UNICODE|JSON_UNESCAPED_SLASHES), "\n";
}
function engineFixture(string $name,string $verb,string $path='',?string $body=null): array {
    global $endpoint,$prefix;
    if (!preg_match('/^'.preg_quote($prefix,'/').'[a-z0-9]+$/D',$name)) {throw new LogicException('Unexpected fixture index');}
    $opts=['method'=>$verb,'ignore_errors'=>true,'header'=>"Content-Type: application/json\r\n",'content'=>$body ?? ''];
    $res=json_decode(file_get_contents("$endpoint/$name$path",false,stream_context_create(['http'=>$opts])), true, flags:JSON_THROW_ON_ERROR);
    if (isset($res['error']) || ($res['errors']??false)) {throw new LogicException(json_encode($res));}
    return $res;
}
function makeFixture(SigmieIndex $index): void {
    global $owned,$docs;
    $name=$index->name();
    $mapping=$index->properties()->get()->toRaw();
    $normalizers=[];
    $collect=function($field) use (&$collect,&$normalizers) {
        if (isset($field['normalizer'])) {$normalizers[$field['normalizer']]=['type'=>'custom','filter'=>['lowercase']];}
        foreach ([...(array)($field['properties']??[]),...(array)($field['fields']??[])] as $child) {$collect($child);}
    };
    foreach ($mapping as $field) {$collect($field);}
    $settings=['number_of_shards'=>1,'number_of_replicas'=>0];
    if ($normalizers!==[]) {$settings['analysis']['normalizer']=$normalizers;}
    engineFixture($name,'PUT','',json_encode(['settings'=>$settings,'mappings'=>['properties'=>(object)$mapping]],JSON_THROW_ON_ERROR));
    $owned[$name]=true;$docs[$name]=[];
}
function seedFixture(SigmieIndex $index,array $documents,bool $refresh):void {
    global $docs;
    $name=$index->name();
    $bulk='';
    foreach ($documents as $doc) {
        $id=(string)(count($docs[$name])+1);
        $docs[$name][]=$doc->_source;
        $bulk.=json_encode(['index'=>['_id'=>$id]])."\n".json_encode($doc->_source)."\n";
    }
    engineFixture($name,'POST','/_bulk?refresh=true',$bulk);
}
function removeFixture(SigmieIndex $index):void { destroyFixture($index->name()); }
function destroyFixture(string $name):void {
    global $owned;
    if (isset($owned[$name])) {engineFixture($name,'DELETE');unset($owned[$name]);}
}

class RecordingTool extends SigmieAnalyticsTool {
    public function result(Request $request):array {
        global $docs;
        $args=[];
        foreach (AnalyticsRequest::KEYS as $key) {if (isset($request[$key])) {$args[$key]=$request[$key];}}
        $name=$this->index->name();
        $row=['args'=>(object)$args,'docs'=>$docs[$name],'field_order'=>array_keys($this->index->properties()->get()->toRaw()),'mapping'=>(object)$this->index->properties()->get()->toRaw(),'private'=>$this->index->exceptFromTools(),'scope'=>$this->baseFilters];
        if (($args['range']??null)==='this_month') {
            $row['docs'][array_key_last($row['docs'])]['created_at']='{today}';
        }
        try {$result=parent::result($request);} catch(Throwable $e) {emitTool([...$row,'error'=>$e->getMessage()]);throw $e;}
        $expected=$result;
        foreach ($expected['hits']['hits']??[] as $i=>$hit) {unset($expected['hits']['hits'][$i]['_index']);}
        emitTool([...$row,'ok'=>$expected]);
        return $result;
    }
}
// Invoke test methods directly. Neither upstream PHPUnit lifecycle hook runs.
// All fixture writes above target a single generated literal name.
$src=file_get_contents($argv[1].'/tests/SigmieAnalyticsToolTest.php');
$src=str_replace(['__DIR__','new SigmieAnalyticsTool(', '$this->indexName = uniqid();','$index->create();','$index->merge(', '$index->delete();'],
    [var_export(realpath($argv[1].'/tests'),true),'new \\RecordingTool(', '$this->indexName = $GLOBALS["prefix"].uniqid();','\\makeFixture($index);','\\seedFixture($index,','\\removeFixture($index);'],$src);
eval(substr($src,5));
foreach ((new ReflectionClass(SigmieAnalyticsToolTest::class))->getMethods(ReflectionMethod::IS_PUBLIC) as $m) {
    $method=$m->getName();
    if ($m->class!==SigmieAnalyticsToolTest::class || $m->isStatic() || !(str_starts_with($method,'test_')||str_contains($m->getDocComment()?:'','@test'))) {continue;}
    if ($method==='tools_suite_includes_the_analytics_tool' || str_contains($method,'description') || str_starts_with($method,'schema_')) {continue;}
    $casePrefix='SigmieAnalyticsToolTest::'.$method;
    $sets=[[]];
    if (preg_match('/@dataProvider (\w+)/',$m->getDocComment()?:'',$match)) {$sets=SigmieAnalyticsToolTest::{$match[1]}();}
    foreach ($sets as $dataset=>$params) {
        $case=$casePrefix.(is_string($dataset)?json_encode($dataset,JSON_THROW_ON_ERROR):'');
        $test=new SigmieAnalyticsToolTest($method);
        (new ReflectionProperty($test,'sigmie'))->setValue($test,$sigmie);
        try {$test->$method(...$params);}
        catch (Throwable $e) {if (!$test->getExpectedException() || !is_a($e,$test->getExpectedException())) {throw $e;}}
        finally {foreach (array_keys($owned) as $name) {destroyFixture($name);}}
    }
}

// Cross-widget and mapping cases using one explicit fixture with missing and multi-valued fields.
$index = new class($sigmie) extends SigmieIndex {
    public function name():string {return $GLOBALS['prefix'].'edges';}
    public function properties():\Sigmie\Mappings\NewProperties {
        $p=new \Sigmie\Mappings\NewProperties;
        $p->datetime('date'); $p->keyword('city'); $p->number('amount'); $p->number('rating');
        $p->keyword('עיר'); $p->number('τιμή'); $p->geoPoint('point');
        $p->nested('items',function($c){
            $c->number('hours'); $c->keyword('status'); $c->keyword('kind');
            $c->date('opened_at'); $c->geoPoint('point');
            $c->nested('replies', fn ($r) => $r->keyword('kind'));
        });
        return $p;
    }
    public function exceptFromTools():array {return ['private_amount'];}
};
makeFixture($index);
try {
    $rows=[
        ['date'=>'2024-01-01','city'=>'Paris','amount'=>5,'point'=>['lat'=>48.8,'lon'=>2.3],'items'=>[
            ['hours'=>2,'status'=>'open','kind'=>'billing','opened_at'=>'2024-01-01','point'=>['lat'=>48.8,'lon'=>2.3],'replies'=>[['kind'=>'customer']]],
            ['hours'=>3,'status'=>'closed','kind'=>'bug','opened_at'=>'2024-01-01','point'=>['lat'=>48.8,'lon'=>2.3],'replies'=>[['kind'=>'agent']]],
        ]],
        ['date'=>'2024-01-01','city'=>'Berlin','amount'=>25,'rating'=>4,'items'=>[['hours'=>1,'status'=>'open','kind'=>'open','opened_at'=>'2023-12-31','point'=>['lat'=>52.5,'lon'=>13.4]]]],
        ['date'=>'2024-01-03','city'=>'Paris','amount'=>40,'rating'=>3],
    ];
    seedFixture($index,array_map(fn($r)=>new \Sigmie\Document\Document($r),$rows),true);
    $tool=new RecordingTool($index);
    $base=['date_field'=>'date','from'=>'2024-01-01','to'=>'2024-01-05'];
    foreach ([
        'SigmieAnalyticsToolAddressedTest::test_trend_accepts_a_minimum_of_two_documents_per_bucket'=>['widget'=>'trend','metric'=>'count','min_doc_count'=>2],
        'SigmieAnalyticsToolAddressedTest::test_ranked_widget_can_use_a_metric_key_that_matches_a_private_field'=>['widget'=>'grouped_metrics','group_by'=>'city','metrics'=>[['key'=>'private_amount','metric'=>'count']],'sort_metric'=>'private_amount','sort'=>'private_amount:asc'],
        'SigmieAnalyticsToolAddressedTest::test_unicode_blank_metric_label_uses_its_key'=>['widget'=>'grouped_metrics','group_by'=>'city','metrics'=>[['key'=>'σύνολο','label'=>"\u{00a0}\u{3000}",'metric'=>'count']]],
        'SigmieAnalyticsToolAddressedTest::percentiles_zero_and_one_hundred_reach_the_widget'=>['widget'=>'percentiles','field'=>'amount','percents'=>'0,100'],
        'SigmieAnalyticsToolAddressedTest::a_histogram_count_reaches_the_widget_without_a_field'=>['widget'=>'histogram_metric','metric'=>'count','bucket_field'=>'amount','bucket_size'=>10],
        'AnalyticsTest::test_date_percentiles_return_numeric_values'=>['widget'=>'percentiles','field'=>'date','percents'=>'0'],
        'AnalyticsTest::test_histogram_keeps_populated_bands_with_a_missing_metric'=>['widget'=>'histogram_metric','metric'=>'avg','bucket_field'=>'amount','field'=>'rating','bucket_size'=>10],
        'AnalyticsTest::grouped_trend_zero_fills_each_group_across_the_full_window'=>['widget'=>'grouped_trend','group_by'=>'city','metric'=>'sum','field'=>'amount'],
        'AnalyticsTest::trend_zero_fills_the_full_requested_window'=>['widget'=>'trend','metric'=>'sum','field'=>'amount'],
        'AnalyticsTest::cumulative_zero_fills_the_full_requested_window'=>['widget'=>'cumulative','metric'=>'sum','field'=>'amount'],
        'AnalyticsTest::cumulative_median_uses_the_metric_order_key'=>['widget'=>'cumulative','metric'=>'median','field'=>'amount'],
        'AnalyticsTest::filters_narrow_the_window'=>['widget'=>'kpi','metric'=>'count','filters'=>"city:'Paris'"],
        'AnalyticsTest::histogram_metric_count_reads_metric_value'=>['widget'=>'histogram_metric','metric'=>'count','bucket_field'=>'amount','field'=>'rating','bucket_size'=>10],
        'AnalyticsTest::nested_analytics_filters_and_sorts_return_the_matching_rows'=>['widget'=>'table','sort'=>'items.hours:desc','filters'=>"items.status:'open'"],
        'SigmieAnalyticsToolAddressedTest::include_hits_stay_inside_the_widget_window'=>['widget'=>'kpi_delta','from'=>'2024-01-03','to'=>'2024-01-05','metric'=>'sum','field'=>'amount','include_hits'=>1,'hit_filters'=>"city:'Paris'"],
        'SigmieAnalyticsToolAddressedTest::a_date_only_bound_stays_in_utc'=>['widget'=>'kpi','from'=>'2024-01-03','to'=>'2024-01-04','metric'=>'count','timezone_offset'=>0],
        'WidgetExecution::geohash_grid'=>['widget'=>'geo','field'=>'point','precision'=>3],
        'WidgetExecution::nested_hours'=>['widget'=>'kpi','metric'=>'sum','field'=>'items.hours','filters'=>"items.status:'open'"],
        'WidgetExecution::nested_or_parent'=>['widget'=>'kpi','metric'=>'sum','field'=>'items.hours','filters'=>"items.status:'open' OR city:'Berlin'"],
        'WidgetExecution::nested_or_mixed_branches'=>['widget'=>'kpi','metric'=>'sum','field'=>'items.hours','filters'=>"(items.status:'open' AND city:'Paris') OR (items.status:'open' AND city:'Berlin')"],
        'WidgetExecution::grouped_trend_ignores_trend_minimum'=>['widget'=>'grouped_trend','group_by'=>'city','metric'=>'sum','field'=>'amount','min_doc_count'=>2],
        'WidgetExecution::nested_trend'=>['widget'=>'trend','metric'=>'sum','field'=>'items.hours'],
        'WidgetExecution::nested_histogram'=>['widget'=>'histogram_metric','metric'=>'sum','field'=>'amount','bucket_field'=>'items.hours','bucket_size'=>2],
        'WidgetExecution::nested_cumulative'=>['widget'=>'cumulative','metric'=>'sum','field'=>'items.hours'],
        'WidgetExecution::nested_summary'=>['widget'=>'stats','field'=>'items.hours'],
        'WidgetExecution::nested_to_parent_trend'=>['widget'=>'grouped_trend','group_by'=>'items.status','metric'=>'sum','field'=>'amount'],
        'NestedWidgetExecution::delta'=>['widget'=>'kpi_delta','metric'=>'sum','field'=>'items.hours','from'=>'2024-01-02','to'=>'2024-01-03'],
        'NestedWidgetExecution::descendant_filter'=>['widget'=>'kpi','metric'=>'sum','field'=>'items.hours','filters'=>"items.replies.kind:'customer'"],
        'NestedWidgetExecution::breakdown'=>['widget'=>'breakdown','group_by'=>'items.status','metric'=>'count'],
        'NestedWidgetExecution::multi_breakdown'=>['widget'=>'multi_breakdown','group_by_fields'=>['items.status','items.kind'],'metric'=>'sum','field'=>'items.hours'],
        'NestedWidgetExecution::union_breakdown'=>['widget'=>'union_breakdown','group_by_fields'=>['items.status','items.kind'],'metric'=>'sum','field'=>'items.hours'],
        'NestedWidgetExecution::grouped_metrics'=>['widget'=>'grouped_metrics','group_by'=>'items.status','metrics'=>[
            ['key'=>'customers','metric'=>'count'],
            ['key'=>'hours','metric'=>'sum','field'=>'items.hours'],
        ],'sort_metric'=>'hours'],
        'NestedWidgetExecution::distribution'=>['widget'=>'distribution','field'=>'items.hours','bucket_size'=>1],
        'NestedWidgetExecution::percentiles'=>['widget'=>'percentiles','field'=>'items.hours','percents'=>'0,50,100'],
        'NestedWidgetExecution::heatmap_same_scope'=>['widget'=>'heatmap','row_field'=>'items.status','col_field'=>'items.kind','metric'=>'sum','field'=>'items.hours'],
        'NestedWidgetExecution::heatmap_parent_columns'=>['widget'=>'heatmap','row_field'=>'items.status','col_field'=>'city'],
        'NestedWidgetExecution::retention'=>['widget'=>'retention','cohort_field'=>'items.opened_at','id_field'=>'city'],
        'NestedWidgetExecution::geo'=>['widget'=>'geo','field'=>'items.point','precision'=>3],
        'NestedWidgetExecution::funnel'=>['widget'=>'funnel','steps'=>[
            ['label'=>'all','filter'=>'amount>0'],
            ['label'=>'open','filter'=>"items.status:'open'"],
        ]],
        'WideBucketExecution::distribution'=>['widget'=>'distribution','field'=>'amount','bucket_size'=>5000000000],
        'WideBucketExecution::histogram_metric'=>['widget'=>'histogram_metric','metric'=>'avg','bucket_field'=>'amount','field'=>'rating','bucket_size'=>5000000000],
        'WideBucketExecution::ignored_for_kpi'=>['widget'=>'kpi','metric'=>'count','bucket_size'=>5000000000],
    ] as $case=>$args) {$tool->result(new Request([...$base,...$args]));}
} finally {destroyFixture($index->name());}
