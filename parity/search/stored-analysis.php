<?php
declare(strict_types=1);
// These are the upstream data provider's declared inputs and expected setting values.
require $argv[1].'/vendor/autoload.php';
require_once $argv[1].'/tests/AnalysisTest.php';
$rows=[];
foreach (Sigmie\Tests\AnalysisTest::storedAnalysisSettings() as $name => $args) {
    [$section,$settings,$expected]=$args;
    $rows[]=['case'=>'AnalysisTest::stored_analysis_settings_survive_restoration"'.$name.'"','section'=>$section,'input'=>$settings,'expected'=>$expected];
}
echo json_encode($rows, JSON_UNESCAPED_UNICODE | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
