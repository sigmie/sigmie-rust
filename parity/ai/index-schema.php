<?php

declare(strict_types=1);

use Laravel\Ai\Tools\Request;
use Sigmie\AI\SigmieIndexSchemaTool;
use Sigmie\Mappings\NewProperties;
use Sigmie\SigmieIndex;

$upstream = $argv[1] ?? __DIR__.'/../../../sigmie';
require $upstream.'/vendor/autoload.php';
require $upstream.'/tests/Stubs/LaravelAiStubs.php';

$properties = new NewProperties;
$properties->text('title')->description('Public product title');
$properties->keyword('brand');
$properties->price('price');
$properties->keyword('secret');
$properties->nested('sections', function (NewProperties $fields): void {
    $fields->keyword('kind');
    $fields->text('body');
    $fields->keyword('note')->description('Internal annotation');
});
$properties->nested('orders', function (NewProperties $fields): void {
    $fields->nested('items', function (NewProperties $items): void {
        $items->keyword('sku');
        $items->object('details', fn (NewProperties $details) => $details->keyword('color'));
    });
});
$index = new class($properties) extends SigmieIndex
{
    public function __construct(private NewProperties $fields) {}
    public function name(): string { return 'products'; }
    public function properties(): NewProperties { return $this->fields; }
    public function exceptFromTools(): array { return ['secret', 'sections.note']; }
};

echo json_encode((new SigmieIndexSchemaTool($index))->result(new Request), JSON_PRETTY_PRINT | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR), PHP_EOL;
