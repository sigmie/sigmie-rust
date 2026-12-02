<?php

declare(strict_types=1);

use Http\Promise\Promise;
use Sigmie\Analytics\Enums\Metric;
use Sigmie\Analytics\Widgets\Widget;
use Sigmie\Base\Drivers\Elasticsearch;
use Sigmie\Base\Drivers\Opensearch;
use Sigmie\Base\ElasticsearchException;
use Sigmie\Base\Http\ElasticsearchConnection;
use Sigmie\Http\Contracts\JSONClient as HttpClient;
use Sigmie\Http\Contracts\JSONRequest;
use Sigmie\Http\JSONClient;
use Sigmie\Http\JSONResponse;
use Sigmie\Mappings\NewProperties;
use Sigmie\Query\Aggregations\Enums\CalendarInterval;
use Sigmie\Sigmie;
use Sigmie\SigmieIndex;

require $argv[1].'/vendor/autoload.php';

function rejectedStatus(array $payload, callable $run): ?int
{
    try {
        $run();
    } catch (ElasticsearchException $error) {
        if (($error->json('json') ?? $error->json()) !== $payload) {
            throw new RuntimeException('Search diagnostics dropped part of the engine payload.', previous: $error);
        }

        return $error->getCode();
    }

    return null;
}

$status = [];
foreach ([
    'complete' => ['timed_out' => false, '_shards' => ['total' => 2, 'successful' => 2, 'failed' => 0]],
    'timeout' => ['timed_out' => true],
    'failed_shard' => ['timed_out' => false, '_shards' => [
        'total' => 2, 'successful' => 1, 'failed' => 1,
        'failures' => [['reason' => ['type' => 'query_shard_exception']]],
    ]],
] as $case => $details) {
    $payload = ['took' => 3, 'hits' => ['total' => ['value' => 1, 'relation' => 'eq'], 'hits' => [
        ['_id' => '1', '_source' => ['name' => 'partial hit']],
    ]], 'aggregations' => ['value' => ['metric' => ['value' => 12]]], ...$details];
    $http = new class($payload) implements HttpClient
    {
        public function __construct(private array $payload) {}

        public function request(JSONRequest $request): JSONResponse
        {
            $body = $request->getUri()->getPath() === '/_msearch' ? ['responses' => [$this->payload]] : $this->payload;

            return new JSONResponse(200, ['Content-Type' => 'application/json'], json_encode($body, JSON_THROW_ON_ERROR));
        }

        public function promise(JSONRequest $request): Promise
        {
            throw new LogicException('Expected a synchronous query.');
        }
    };
    $sigmie = new Sigmie(new ElasticsearchConnection($http));
    $analytics = $sigmie->analytics('orders', 'date')->kpi('value', Metric::Sum, 'amount');
    $orders = new class($sigmie) extends SigmieIndex
    {
        public function name(): string
        {
            return 'orders';
        }

        public function properties(): NewProperties
        {
            return new NewProperties;
        }
    };
    $batch = $sigmie->newMultiSearch();
    $batch->newAnalytics($orders, 'date', 'dashboard');
    $formatted = $analytics->formatResponseWithHits($payload);
    $status[$case] = [
        'payload' => $payload,
        'dashboard' => rejectedStatus($payload, $analytics->getWithHits(...)),
        'search' => rejectedStatus($payload, fn () => $sigmie->rawQuery('orders', ['size' => 1])),
        'batch' => rejectedStatus($payload, $batch->get(...)),
        'formatted' => $formatted['timed_out'],
        'offline' => $formatted,
    ];
}

$endpoint = $argv[2] ?? 'http://127.0.0.1:9277';
$driver = getenv('SIGMIE_TEST_ENGINE') === 'opensearch' ? new Opensearch : new Elasticsearch;
$sigmie = new Sigmie(new ElasticsearchConnection(JSONClient::create([$endpoint]), $driver));
$zone = new DateTimeZone('America/New_York');
$windows = [];
foreach ([
    'dst_and_milliseconds' => [
        'd/m/Y \a\t H:i:s.v O', "dd/MM/uuuu 'at' HH:mm:ss.SSS xx", 'date', CalendarInterval::Hour,
        '2024-03-10 03:00:00.123456', '2024-03-10 04:00:00.456789',
        [
            '2024-03-10T05:59:59.789Z', '2024-03-10T05:59:59.790Z', '2024-03-10T07:00:00.122Z',
            ['2024-03-10T07:00:00.123Z', '2024-03-10T08:00:00.456Z'],
            '2024-03-10T08:00:00.455Z', '2024-03-10T08:00:00.456Z',
        ],
    ],
    'quoted_literal_without_offset' => [
        "d.m.Y \o'\c\l\o\c\k", "dd.MM.uuuu 'o''clock'", 'date', CalendarInterval::Day,
        '2024-01-02 12:00:00', '2024-01-03 12:00:00',
        [
            '2024-01-01T00:00:00Z', '2024-01-01T23:59:59.999Z',
            ['2024-01-02T00:00:00Z', '2024-01-03T00:00:00Z'],
            '2024-01-02T23:59:59.999Z', '2024-01-03T00:00:00Z',
        ],
    ],
    'microseconds_with_colon_offset' => [
        'Y-m-d\TH:i:s.uP', 'strict_date_optional_time_nanos', 'date_nanos', CalendarInterval::Hour,
        '2024-01-02 00:00:00.123456', '2024-01-02 01:00:00.123456',
        [
            '2024-01-02T05:00:00.123455999Z',
            ['2024-01-02T05:00:00.123456000Z', '2024-01-02T06:00:00.123456000Z'],
            '2024-01-02T06:00:00.123455999Z', '2024-01-02T06:00:00.123456000Z',
        ],
    ],
    'meridian_and_named_zone' => [
        'Y-m-d h:i:s A e', 'uuuu-MM-dd hh:mm:ss a VV', 'date', CalendarInterval::Hour,
        '2024-03-10 11:00:00.123456', '2024-03-10 13:00:00.654321',
        [
            '2024-03-10T14:59:59.999Z',
            ['2024-03-10T15:00:00Z', '2024-03-10T17:00:00Z'],
            '2024-03-10T16:59:59.999Z', '2024-03-10T17:00:00Z',
        ],
    ],
    'year_and_month_defaults' => [
        'Y-m', 'uuuu-MM', 'date', CalendarInterval::Month,
        '2024-02-20 04:15:00', '2024-03-20 04:15:00',
        [
            '2024-01-31T23:59:59.999Z', '2024-02-01T00:00:00Z',
            ['2024-02-29T23:59:59.999Z', '2024-03-01T00:00:00Z'], '2024-03-01T00:00:00Z',
        ],
    ],
    'render_only_dst_flag_falls_back_to_input' => [
        'Y-m-d I', "uuuu-MM-dd '0'", 'date', CalendarInterval::Day,
        '2024-01-02 12:00:00.123456', '2024-01-03 12:00:00.654321',
        [
            '2024-01-02T00:00:00Z', '2024-01-02T16:59:59.999Z',
            ['2024-01-02T17:00:00.124Z', '2024-01-03T00:00:00Z'],
            '2024-01-03T00:00:00Z',
        ],
    ],
    'calendar_dates_use_named_utc' => [
        'Y-m-d e', 'uuuu-MM-dd VV', 'date', CalendarInterval::Day,
        '2024-01-01 20:00:00', '2024-01-02 20:00:00',
        ['2024-01-01', '2024-01-02', '2024-01-03'],
        true,
    ],
] as $case => $scenario) {
    [$format, $mappingFormat, $type, $interval, $start, $end, $dates] = $scenario;
    $calendarDays = $scenario[7] ?? false;
    $from = new DateTimeImmutable($start, $zone);
    $to = new DateTimeImmutable($end, $zone);
    $mapping = [
        'date' => ['type' => $type, 'format' => implode('||', array_unique([$mappingFormat, 'strict_date_optional_time_nanos']))],
        'amount' => ['type' => 'integer'],
    ];
    if ($calendarDays) {
        $mapping['date']['meta'] = ['type' => 'date'];
    }
    $index = 'sigmie-custom-windows-'.bin2hex(random_bytes(6));
    $request = static function (string $method, string $suffix, string $body = '') use ($endpoint, $index): array {
        return json_decode(file_get_contents($endpoint.'/'.$index.$suffix, false, stream_context_create(['http' => [
            'method' => $method, 'header' => "Content-Type: application/json\r\n", 'content' => $body,
        ]])), true, flags: JSON_THROW_ON_ERROR);
    };
    $request('PUT', '', json_encode([
        'settings' => ['number_of_shards' => 1, 'number_of_replicas' => 0],
        'mappings' => ['properties' => $mapping],
    ], JSON_THROW_ON_ERROR));
    try {
        $docs = [];
        $bulk = '';
        foreach ($dates as $i => $date) {
            $id = (string) ($i + 1);
            $docs[] = ['date' => $date, 'amount' => $i + 1];
            $bulk .= json_encode(['index' => ['_id' => $id]], JSON_THROW_ON_ERROR)."\n";
            $bulk .= json_encode($docs[$i], JSON_THROW_ON_ERROR)."\n";
        }
        if ($request('POST', '/_bulk?refresh=true', $bulk)['errors']) {
            throw new RuntimeException('Failed to seed custom window fixture.');
        }
        $analytics = $sigmie->analytics($index, 'date', $from, $to)->format($format);
        $bucketZone = $calendarDays ? null : $zone->getName();
        if ($calendarDays) {
            $properties = new NewProperties;
            $properties->date('date');
            $analytics->properties($properties);
        } else {
            $analytics->timezone($bucketZone);
        }
        $analytics->kpiDelta('delta', Metric::Sum, 'amount', window: [$from, $to])
            ->trend('trend', Metric::Count, interval: $interval)
            ->search(fn ($search) => $search->size(20)->postFilter($analytics->hitsQuery('')));
        [, $query] = $analytics->toMultiSearch();
        $result = $analytics->getWithHits();
        $ids = array_column($result['hits']['hits'], '_id');
        sort($ids, SORT_STRING);
        $histogram = $query['aggs']['trend']['aggs']['series']['date_histogram'];
        $windows[$case] = [
            'format' => $format, 'mapping' => $mapping, 'docs' => $docs,
            'from' => $from->format('Y-m-d\TH:i:s.uP'), 'to' => $to->format('Y-m-d\TH:i:s.uP'),
            'zone' => $bucketZone, 'interval' => $interval->name,
            'post_filter' => $query['post_filter']['range']['date'],
            'previous' => $query['aggs']['delta']['aggs']['previous']['filter']['range']['date'],
            'trend' => $histogram['script']['params'],
            'extended_bounds' => $histogram['extended_bounds'],
            'histogram_time_zone' => $histogram['time_zone'] ?? null,
            'ids' => $ids, 'widgets' => $result['widgets'],
        ];
    } finally {
        $request('DELETE', '');
    }
}

$patterns = [];
foreach ([
    ['America/New_York', '2024-03-10 03:00:00.123456', [
        'Y-m-d h:i A T', 'Y-m-d g:i a', 'Y-m-d e', 'Y-m-d T', 'e', 'T', 'Y-z', 'z', 'z-Y', 'D', 'l',
        'D Y-m', 'Y-m-d H A', 'a g', 'g', 'A', 'v', 'm-d', 'jY', 'jny', 'lF', 'Y?m', 'Y!m', 'Y|',
        'Y+', 'Y#', 'Y*m', 'Y.m+d', 'Y-m-d U.u', 'Y+X', 'S', 'U', 'c', 'r', '',
        'Y N S w W t L o X x y B g h G H a A e I O P p T Z c r U', "☀ \\Y \\a \\\\ Q",
    ]],
    ['America/New_York', '2024-11-03T06:45:00.123456Z', [
        'Y-m-d H:i:s e', 'Y-m-d H:i:s T', 'Y-m-d H:i:s P', 'Y-m-d H:i:s P e',
    ]],
    ['Europe/Berlin', '2024-10-27T00:45:00.123456Z', ['Y-m-d H:i:s e', 'Y-m-d H:i:s P e', 'Y-m-d H:i:s T e']],
    ['Europe/Paris', '1900-01-02 14:15:16.123456', ['Y-m-d H:i:s e', 'Y-m-d H:i:s T', 'e T I O P p Z', 'c']],
    ['Europe/London', '2024-01-01 03:00:00.123456', ['e T I O P p Z']],
    ['Europe/Dublin', '2024-01-01 03:00:00.123456', ['e T I O P p Z']],
    ['America/Sao_Paulo', '2018-11-04 03:00:00.123456', ['Y-m-d e', 'Y-m-d T']],
    ['UTC', '-0001-01-02 03:04:05.123456', ['Y X x y o W c r U', 'Y-m-d', 'X-m-d', 'x-m-d']],
    ['UTC', '+10000-01-02 03:04:05.123456', ['Y X x y o W c r U', 'Y-m-d', 'X-m-d', 'x-m-d']],
    ['+05:30', '1969-12-31 13:30:15.123456', ['Y-m-d H:i:s e', 'Y-m-d H:i:s T', 'T O P p I Z B U', 'U.v']],
    ['-00:00:30', '1969-01-03 07:04:05.123456', ['Y-m-d H:i:s e', 'e T I O P p Z']],
] as [$name, $start, $formats]) {
    $timezone = new DateTimeZone($name);
    $date = new DateTimeImmutable($start, $timezone)->setTimezone($timezone);
    foreach ($formats as $format) {
        $formatted = Widget::formatWindowBound($date, $format);
        $parser = match ($format) {
            'c' => DateTimeInterface::ATOM,
            'r' => DateTimeInterface::RFC2822,
            default => $format,
        };
        $bound = DateTimeImmutable::createFromFormat('!'.$parser, $formatted, new DateTimeZone('UTC'));
        $patterns[] = [
            'timestamp' => $date->getTimestamp(), 'micros' => (int) $date->format('u'),
            'zone' => $name, 'offset' => $date->getOffset(), 'format' => $format, 'text' => $formatted,
            'bound_timestamp' => ($bound ?: $date)->getTimestamp(),
            'bound_micros' => (int) ($bound ?: $date)->format('u'),
        ];
    }
}

echo json_encode(['status' => $status, 'windows' => $windows, 'patterns' => $patterns], JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_THROW_ON_ERROR), "\n";
