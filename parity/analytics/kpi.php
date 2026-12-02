<?php

declare(strict_types=1);

use Sigmie\Analytics\Enums\Metric;
use Sigmie\Analytics\Widgets\Kpi;

require $argv[1].'/vendor/autoload.php';

$from = new DateTimeImmutable('2024-01-01T00:00:00+00:00');
$to = new DateTimeImmutable('2024-01-04T00:00:00+00:00');
$definitions = [];
foreach (Metric::cases() as $metric) {
    $field = $metric === Metric::Count ? '' : 'amount';
    $widget = new Kpi('sales[net]', 'date', $from, $to, DateTimeInterface::ATOM, $metric, $field);
    $definitions[$metric->value] = $widget->toRaw();
}
echo json_encode($definitions, JSON_PRETTY_PRINT | JSON_THROW_ON_ERROR), "\n";
