<?php

declare(strict_types=1);

use PhpParser\Node;
use PhpParser\NodeTraverser;
use PhpParser\NodeVisitorAbstract;
use PhpParser\ParserFactory;
use PhpParser\PrettyPrinter\Standard;
use Sigmie\Analytics\QueryRecipe;
use Sigmie\Tests\QueryRecipeTest;

require $argv[1].'/vendor/autoload.php';

function recordRecipe(string $op, array $input, callable $call): mixed
{
    global $case;
    try {
        $result = $call();
        $expected = match ($op) {
            'create' => ['normalized' => $result->toArray(), 'hash' => $result->hash()],
            'bind' => $result->toArray(),
            'validate' => true,
            'filter' => json_decode(json_encode($result->toRaw(), JSON_THROW_ON_ERROR), false, flags: JSON_THROW_ON_ERROR),
            default => $result,
        };
        $row = ['ok' => $expected];
    } catch (InvalidArgumentException $exception) {
        $row = ['error' => $exception->getMessage()];
    }
    echo json_encode(['case' => $case, 'op' => $op, ...$input, ...$row], JSON_THROW_ON_ERROR | JSON_PRESERVE_ZERO_FRACTION), "\n";
    if (isset($exception)) {
        throw $exception;
    }
    return $result;
}

function recordCreate(array $definition): QueryRecipe
{
    return recordRecipe('create', compact('definition'), fn () => QueryRecipe::fromArray($definition));
}

function recordBind(QueryRecipe $recipe, array $bindings): mixed
{
    return recordRecipe('bind', ['definition' => $recipe->toArray(), 'bindings' => (object) $bindings], fn () => $recipe->bind($bindings));
}

function recordValidate(QueryRecipe $recipe, $index): QueryRecipe
{
    return recordRecipe('validate', ['definition' => $recipe->toArray(), 'mapping' => (object) $index->properties()->get()->toRaw()], fn () => $recipe->validateAgainst($index));
}

function recordFilter($properties, string $filter): mixed
{
    return recordRecipe('filter', ['mapping' => (object) $properties->get()->toRaw(), 'filter' => $filter], fn () => (new \Sigmie\Parse\FilterParser($properties))->parse($filter));
}

function recordFingerprint($index): string
{
    return recordRecipe('fingerprint', ['mapping' => (object) $index->properties()->get()->toRaw()], fn () => QueryRecipe::contractFingerprint($index));
}

// The upstream index fixture requires only its declared properties. Omit its network create.
$source = file_get_contents($argv[1].'/tests/QueryRecipeTest.php');
$source = str_replace(['new class($this->sigmie)', '$index->create();'], ['new class((new \\ReflectionClass(Sigmie::class))->newInstanceWithoutConstructor())', ''], $source);
$source = str_replace("__DIR__", var_export(realpath($argv[1]."/tests"), true), $source);
// Capture both public bound requests from the live-only date-cardinality example.
$source = preg_replace('/\$index->merge\(\[.*?refresh: true\);/s', '', $source);
$source = preg_replace('/\$this->assertEquals\(2, \$tool->result\(new Request\((.*?)\)\)\[.*?;/','$1;', $source);
$visitor = new class extends NodeVisitorAbstract {
    public function leaveNode(Node $node): ?Node {
        if (!($node instanceof Node\Expr\StaticCall || $node instanceof Node\Expr\MethodCall) || !($node->name instanceof Node\Identifier)) {
            return null;
        }
        $method = $node->name->toString();
        if ($node instanceof Node\Expr\StaticCall && $node->class instanceof Node\Name && $node->class->toString() === 'QueryRecipe') {
            $fn = ['fromArray' => 'recordCreate', 'contractFingerprint' => 'recordFingerprint'][$method] ?? null;
            $args = $node->args;
        } elseif ($node instanceof Node\Expr\MethodCall && $method === 'parse' && $node->var instanceof Node\Expr\New_
            && $node->var->class instanceof Node\Name && $node->var->class->toString() === 'FilterParser') {
            $fn = 'recordFilter';
            $args = [...$node->var->args, ...$node->args];
        } elseif ($node instanceof Node\Expr\MethodCall) {
            $fn = ['bind' => 'recordBind', 'validateAgainst' => 'recordValidate'][$method] ?? null;
            $args = [new Node\Arg($node->var), ...$node->args];
        }
        return isset($fn) ? new Node\Expr\FuncCall(new Node\Name\FullyQualified($fn), $args) : null;
    }
};
$tree = (new ParserFactory)->createForHostVersion()->parse($source);
eval((new Standard)->prettyPrint((new NodeTraverser($visitor))->traverse($tree)));
foreach ((new ReflectionClass(QueryRecipeTest::class))->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
    $name = $method->getName();
    if ($method->class !== QueryRecipeTest::class || !(str_starts_with($name,'test_') || str_contains($method->getDocComment() ?: '', '@test'))) {
        continue;
    }
    $case = 'QueryRecipeTest::'.$name;
    $test = new QueryRecipeTest($name);
    try {
        $test->$name();
    } catch (InvalidArgumentException $exception) {
        if ($test->getExpectedException() !== $exception::class || !str_contains($exception->getMessage(), $test->getExpectedExceptionMessage() ?? '')) {
            throw $exception;
        }
    }
}

$case = 'RecipeContract::generated_multifields_are_not_declared_arguments';
$index = new class((new ReflectionClass(\Sigmie\Sigmie::class))->newInstanceWithoutConstructor()) extends \Sigmie\SigmieIndex {
    public function name(): string { return 'orders'; }
    public function properties(): \Sigmie\Mappings\NewProperties {
        $properties = new \Sigmie\Mappings\NewProperties;
        $properties->datetime('date');
        $properties->text('label')->keyword();

        return $properties;
    }
};
$recipe = QueryRecipe::fromArray([
    'dataset' => 'orders',
    'template' => ['widget' => 'breakdown', 'metric' => 'count', 'date_field' => 'date', 'group_by' => 'label.keyword'],
]);
try {
    recordValidate($recipe, $index);
    throw new LogicException('Expected recipe validation to reject the generated multifield.');
} catch (InvalidArgumentException $exception) {
    if ($exception->getMessage() !== 'Query recipe group_by field [label.keyword] does not exist in the index.') {
        throw $exception;
    }
}
