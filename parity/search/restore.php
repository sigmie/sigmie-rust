<?php
declare(strict_types=1);
// Replay each standalone analysis restoration test, recording its real PHP component output.
require $argv[1].'/vendor/autoload.php';
use PhpParser\Node;
use PhpParser\Node\Expr;

function record_component(string $class, ...$args): mixed {
    global $case, $rows;
    $result = $class::fromRaw(...$args);
    $prefix = 'Sigmie\\Index\\Analysis\\';
    if (str_starts_with($class,$prefix)) {
        $type = match (true) {
            $class === $prefix.'Analysis' => 'analysis',
            str_contains($class,'\\TokenFilter\\') => 'filter',
            str_contains($class,'\\Tokenizers\\') => 'tokenizer',
            str_contains($class,'\\CharFilter\\') => 'char_filter',
            default => null,
        };
        if ($type!==null) {
            $rows[]=['case'=>$case,'type'=>$type,'input'=>$args[0],'output'=>$result->toRaw()];
        }
    }
    return $result;
}
$tree=(new PhpParser\ParserFactory)->createForHostVersion()->parse(file_get_contents($argv[1].'/tests/AnalysisAddressedTest.php'));
$printer=new PhpParser\PrettyPrinter\Standard;
$visitor=new class extends PhpParser\NodeVisitorAbstract {
    public function leaveNode(Node $node): ?Node {
        if ($node instanceof Expr\StaticCall && $node->class instanceof Node\Name && $node->name instanceof Node\Identifier && $node->name->name==='fromRaw') {
            return new Expr\FuncCall(new Node\Name\FullyQualified('record_component'),[new Node\Arg(new Expr\ClassConstFetch($node->class,'class')),...$node->args]);
        }
        return null;
    }
};
$methods=[];
foreach ((new PhpParser\NodeFinder)->findInstanceOf($tree,Node\Stmt\ClassMethod::class) as $m) {
    $body=$printer->prettyPrint($m->stmts ?? []);
    if(str_contains($body,'::fromRaw(') && !preg_match('/\$this->(?:indexBuilder|sigmie|with|for)|->create\(|->analyze\(/',$body)) {
        $methods[$m->name->name]=$m->getDocComment()?->getText() ?? '';
    }
}
eval($printer->prettyPrint((new PhpParser\NodeTraverser($visitor))->traverse($tree)));
$rows=[];
foreach($methods as $method=>$doc) {
    $test=new Sigmie\Tests\AnalysisAddressedTest($method);
    $data=[[]];
    if(preg_match('/@dataProvider (\w+)/',$doc,$m)) { $data=$test->{$m[1]}(); }
    foreach($data as $key=>$args) {
        $case='AnalysisAddressedTest::'.$method.($args?'"'.$key.'"':'');
        $test->$method(...$args);
    }
}
echo json_encode($rows, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
