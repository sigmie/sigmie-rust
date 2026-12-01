<?php

declare(strict_types=1);

// Capture the parser calls made by upstream offline PHPUnit methods. The PHP
// checkout stays read-only. Run from this crate with the checkout as argument.
use Sigmie\Parse\FilterParser;
use Sigmie\Parse\SortParser;
use Sigmie\Parse\FacetParser;
use Sigmie\Query\Queries\Compound\Boolean;

$root = realpath($argv[1]);
require $root.'/vendor/autoload.php';

trait RecordCalls
{
    private function record(string $action, string $input, callable $call): mixed
    {
        global $case, $schemas, $records;
        $mapping = $this->properties->toRaw();
        $disjunctive = array_values(array_filter($this->properties->fieldNames(), fn ($name) => method_exists($this->properties->get($name), 'isFacetDisjunctive') && $this->properties->get($name)->isFacetDisjunctive()));
        $schema = ['mapping' => $mapping, 'disjunctive' => $disjunctive];
        $id = substr(hash('sha256', json_encode($schema)), 0, 12);
        $row = ['case' => $case, 'schema' => $id, 'action' => $action, 'input' => $input, 'strict' => $this->throwOnError];
        try {
            $result = $call();
            $row['value'] = $result instanceof Boolean ? $result->toRaw() : $result;
            $row['errors'] = $this->errors();
            return $result;
        } catch (\Sigmie\Parse\ParseException $e) {
            $row['rejected'] = true;
            throw $e;
        } finally {
            // The terms-limit and other large cases have dedicated generated Rust inputs.
            if (strlen($input) < 4096) {
                $schemas[$id] = $schema;
                $records[] = $row;
            }
        }
    }
}
class RecordedFilter extends FilterParser {
    use RecordCalls;
    public function parse(string $string): Boolean { return $this->record('filter', $string, fn () => parent::parse($string)); }
}
class RecordedSort extends SortParser {
    use RecordCalls;
    public function parse(string $string): array { return $this->record('sort', $string, fn () => parent::parse($string)); }
}
class RecordedFacets extends FacetParser {
    use RecordCalls;
    public function parseFilterString(string $string): string { return $this->record('selection', $string, fn () => parent::parseFilterString($string)); }
}

$schemas = [];
$records = [];
foreach (['FilterParserTest','FacetParserTest','SortParserTest'] as $name) {
    $file = $root.'/tests/'.$name.'.php';
    $source = file_get_contents($file);
    $lines = explode("\n", $source);
    foreach (['FilterParser' => 'RecordedFilter', 'FacetParser' => 'RecordedFacets', 'SortParser' => 'RecordedSort'] as $parser => $recorder) {
        $source = str_replace("use Sigmie\\Parse\\$parser;", "use $recorder as $parser;", $source);
    }
    eval(substr($source, 5));
    $class = new ReflectionClass('Sigmie\\Tests\\'.$name);
    foreach ($class->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
        if ($method->getDeclaringClass()->getName() !== $class->getName()) { continue; }
        $doc = (string) $method->getDocComment();
        if (!str_contains($doc, '@withoutCluster') && !in_array($method->name, [
            'test_term_facet_parameters_are_validated_before_search', 'test_a_restored_field_elasticsearch_cannot_sort_on_is_not_sortable',
            'malformed_filter_strings_throw_a_parse_exception', 'test_geo_sort_accepts_a_decimal_point_without_fractional_digits',
        ], true)) { continue; }
        $body = implode("\n", array_slice($lines, $method->getStartLine()-1, $method->getEndLine()-$method->getStartLine()+1));
        if (str_contains($body, '$this->sigmie') || str_contains($body, '$this->elasticsearchConnection')) { continue; }
        $instance = $class->newInstance($method->name);
        $datasets = [[]];
        if ($method->getNumberOfRequiredParameters()) {
            if (!preg_match('/@dataProvider (\w+)/', $doc, $provider)) { continue; }
            $datasets = $instance->{$provider[1]}();
        }
        foreach ($datasets as $dataset => $args) {
            $case = $name.'::'.$method->name.(count($args) ? '"'.$dataset.'"' : '');
            try { $method->invokeArgs($instance, $args); }
            catch (\Sigmie\Parse\ParseException $e) { /* Expected strict-mode error. */ }
        }
    }
}
echo json_encode(['schemas'=>$schemas,'records'=>$records], JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
