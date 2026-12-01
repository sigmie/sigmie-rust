<?php
declare(strict_types=1);

use Sigmie\AI\SigmieAnalyticsTool;
use Sigmie\Mappings\NewProperties;
use Sigmie\SigmieIndex;
use Sigmie\Tests\Stubs\FakeJsonSchema;

require $argv[1].'/vendor/autoload.php';
require $argv[1].'/tests/Stubs/LaravelAiStubs.php';
$index = new class extends SigmieIndex {
    public function __construct() {}
    public function name(): string {return 'index_placeholder';}
    public function properties(): NewProperties {
        $p = new NewProperties;
        $p->date('date_placeholder');
        $p->number('number_placeholder');
        $p->keyword('group_placeholder');
        $p->keyword('second_placeholder');
        $p->geoPoint('geo_placeholder');
        return $p;
    }
};
$tool = new SigmieAnalyticsTool($index);
$properties = [];
foreach ($tool->schema(new FakeJsonSchema) as $key => $type) {
    $properties[$key] = array_filter([
        'type' => $type->nullable ? [$type->type, 'null'] : $type->type,
        'description' => $type->descriptionText, 'enum' => $type->choices,
        'minimum' => $type->minimum, 'maximum' => $type->maximum,
        'pattern' => $type->pattern, 'default' => $type->defaultValue,
    ], fn ($v) => $v !== null);
}
[$guide, $examples] = explode("\n\nExamples (`widget` → arguments):\n", $tool->description());
$guide = str_replace([': date_placeholder', ': number_placeholder', ': group_placeholder, second_placeholder', ': geo_placeholder'],
    [': {timeline_fields}', ': {numeric_fields}', ': {keyword_fields}', ': {geo_fields}{private_note}'], $guide);
$examples = array_map(function ($line) {
    [$label, $args] = explode(': ', substr($line, 2), 2);
    return [$label, json_decode($args, true, flags: JSON_THROW_ON_ERROR)];
}, explode("\n", $examples));
echo json_encode(compact('properties','guide','examples'), JSON_PRETTY_PRINT|JSON_UNESCAPED_UNICODE|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR), "\n";
