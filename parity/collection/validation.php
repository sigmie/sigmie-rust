<?php

declare(strict_types=1);

use Sigmie\Document\Document;
use Sigmie\Mappings\NewProperties;
use Sigmie\Semantic\DocumentProcessor;
use Sigmie\Mappings\Types\Object_;

require $argv[1].'/vendor/autoload.php';

$props = new NewProperties;
$props->integer('0');
$props->nested('cast', function (NewProperties $fields): void {
    $fields->integer('screen_time');
    $fields->keyword('role');
});
$props->object('director', function (NewProperties $fields): void {
    $fields->object('details', fn (NewProperties $detail) => $detail->integer('birth_year'));
});
$opaque = new NewProperties;
$opaque->integer('ignore');
$props->add(new Object_('opaque', $opaque, ['enabled' => false]));
$props->datetime('released');
$props->date('calendar');
$props->datetime('release_epoch')->format('epoch_second');
$props->date('archive_epoch')->format('epoch_millis');
$props->range('window')->integer();
$processor = new DocumentProcessor($props->get());
$rows = [];
foreach ([
    '{"cast":[null,{"screen_time":12,"role":"Neo"}],"director.details":{"birth_year":1970}}',
    '{"cast":[{"screen_time":"bad"}]}',
    '{"cast":"nope"}',
    '{"director":"Nolan"}',
    '{"director.details":"nope"}',
    '{"director":{"details":[1,2]}}',
    '{"director.details.birth_year":2000,"director":{"details":{"birth_year":"invalid"}}}',
    '{"director.details":{"birth_year":2000},"director":{"details.birth_year":"invalid"}}',
    '{"director.details.birth_year":"invalid","director":{"details":{"birth_year":2000}}}',
    '{"0":"invalid","cast":[{"role":1}]}',
    '{"released":["2024-01-01T12:34:56+01:00:30","2024-01-01T12:34:56+010030"],"release_epoch":-0.25,"archive_epoch":"1234.5"}',
    '{"calendar":"2024-02-30"}',
    '{"released":"2024-01-01T03:04"}',
    '{"window":{"gte":2,"lt":2}}',
    '{"window":{"gte":"bad"}}',
    '{"window":{"other":2}}',
    '{"opaque":{"ignore":"anything"},"cast":[],"0":0}',
] as $json) {
    $source = json_decode($json, flags: JSON_THROW_ON_ERROR);
    $error = null;
    try {
        $processor->validateFields(new Document((array) $source));
    } catch (InvalidArgumentException $exception) {
        $error = $exception->getMessage();
    }
    $rows[] = compact('source', 'error');
}
echo json_encode(['properties' => $props->get()->toRaw(), 'cases' => $rows], JSON_THROW_ON_ERROR | JSON_PRETTY_PRINT), "\n";
