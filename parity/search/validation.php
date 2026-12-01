<?php

declare(strict_types=1);

// Capture the direct Field::validate inputs and verdicts from upstream mapping tests.
// Rewrite the test calls in memory so their setup, data providers, and assertions stay upstream.
require $argv[1].'/vendor/autoload.php';
use PhpParser\Node;
use PhpParser\Node\Expr;
use PhpParser\NodeTraverser;
use PhpParser\NodeVisitorAbstract;

$visitor = new class extends NodeVisitorAbstract {
    public function leaveNode(Node $node): ?Node {
        if ($node instanceof Expr\MethodCall && $node->name instanceof Node\Identifier && $node->name->name === 'validate') {
            return new Expr\FuncCall(new Node\Name\FullyQualified('record_validation'), [new Node\Arg($node->var), ...$node->args]);
        }
        return null;
    }
};
$records = [];
function record_validation($field, $key, $input, ...$args): array {
    global $case, $records;
    $result = $field->validate($key, $input, ...$args);
    $mapping = $field->toRaw()[$field->name] ?? ['type' => $field->type()];
    // PHP lists with a mapped child named "0" are objects on the JSON wire.
    if (isset(((array)($mapping['properties'] ?? []))['0']) && is_array($input)) {
        $input = ($mapping['type'] ?? '') === 'nested'
            ? array_map(fn ($item) => is_array($item) ? (object) $item : $item, $input)
            : (object) $input;
    }
    $row = ['case' => $case, 'mapping' => $mapping, 'name' => $key, 'input' => $input, 'valid' => $result[0]];
    if ($args !== []) { $row['engine'] = $args[0]->value; }
    // JSON has no token for NAN/INF. Long repeated strings stay small on disk.
    if (is_string($input) && strlen($input) > 1024 && preg_match('/^(.)\1*$/su', $input, $m)) {
        $row['repeat'] = mb_strlen($input); $row['input'] = $m[1];
    }
    $json = json_encode($row, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES);
    if ($json !== false && strlen($json) <= 8192) { $records[] = $row; }
    return $result;
}
$printer = new PhpParser\PrettyPrinter\Standard;
$finder = new PhpParser\NodeFinder;
$parser = (new PhpParser\ParserFactory)->createForHostVersion();
foreach (['MappingsAddressedTest','MappingsTest'] as $name) {
    $tree = $parser->parse(file_get_contents($argv[1].'/tests/'.$name.'.php'));
    $methods = [];
    foreach ($finder->findInstanceOf($tree, Node\Stmt\ClassMethod::class) as $method) {
        $body = $printer->prettyPrint($method->stmts ?? []);
        $doc = $method->getDocComment()?->getText() ?? '';
        if ($method->isPublic() && (str_starts_with($method->name->name, 'test_') || str_contains($doc,'@test'))
            && str_contains($body, '->validate(') && !$method->params && !preg_match('/->(?:create|getMapping|newIndex)\(/', $body)) {
            $methods[] = $method->name->name;
        }
    }
    eval($printer->prettyPrint((new NodeTraverser($visitor))->traverse($tree)));
    $class = 'Sigmie\\Tests\\'.$name;
    foreach ($methods as $method) {
        $case = $name.'::'.$method;
        (new $class($method))->$method();
    }
}
echo json_encode($records,JSON_UNESCAPED_UNICODE|JSON_UNESCAPED_SLASHES|JSON_THROW_ON_ERROR), "\n";
