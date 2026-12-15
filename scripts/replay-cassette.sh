#!/usr/bin/env bash
# Write a deterministic OTLP/JSON cassette for scripts/replay-diff.sh: one
# request per line as {"path": "/v1/traces|logs|metrics", "body": {...}}, in
# the order to send them. The same arguments always give the same bytes.
#
# Usage: scripts/replay-cassette.sh <out.jsonl> [base-epoch-seconds] [requests-per-signal]
# The base time defaults to the start of the current hour, so the data is
# inside retention; pass it explicitly to regenerate an identical cassette later.
set -euo pipefail
out=${1:?usage: replay-cassette.sh <out.jsonl> [base-epoch-seconds] [requests-per-signal]}
base=${2:-$(($(date +%s) / 3600 * 3600))}
reqs=${3:-40}
duckdb -no-agent -batch -c "
SET threads = 1;
CREATE MACRO s(k, v) AS json_object('key', k, 'value', json_object('stringValue', v::VARCHAR));
CREATE MACRO i(k, v) AS json_object('key', k, 'value', json_object('intValue', v::VARCHAR));
CREATE MACRO d(k, v) AS json_object('key', k, 'value', json_object('doubleValue', v::DOUBLE));
CREATE MACRO b(k, v) AS json_object('key', k, 'value', json_object('boolValue', v::BOOLEAN));
CREATE MACRO ns(n) AS (${base}::BIGINT * 1000000000 + n::BIGINT * 1000000)::VARCHAR;
CREATE MACRO res(r) AS json_object('attributes', json_array(
  s('service.name', 'svc-' || (r % 3)), s('service.namespace', 'replay'), s('host.name', 'host-' || (r % 5))));

-- 50 spans per request: 5 traces of 10 spans, a root and a chain of children.
CREATE TABLE span AS
SELECT r, n, r * 5 + n // 10 AS t, n % 10 AS depth
FROM range(${reqs}) q(r), range(50) x(n);
CREATE TABLE traces AS
SELECT r, 0 AS ord, '/v1/traces' AS path, json_object('resourceSpans', json_array(json_object(
  'resource', res(r),
  'scopeSpans', json_array(json_object(
    'scope', json_object('name', 'replay.cassette', 'version', '1'),
    'spans', to_json(list(json_object(
      'traceId', md5('t' || t),
      'spanId', left(md5('s' || t || ':' || depth), 16),
      'parentSpanId', CASE WHEN depth > 0 THEN left(md5('s' || t || ':' || (depth - 1)), 16) ELSE '' END,
      'name', CASE depth WHEN 0 THEN 'GET /items/{id}' WHEN 1 THEN 'SELECT items' ELSE 'step ' || depth END,
      'kind', 1 + depth % 5,
      'startTimeUnixNano', ns(r * 1000 + n * 7 + depth),
      'endTimeUnixNano', ns(r * 1000 + n * 7 + depth + 1 + (t * 13 + depth) % 40),
      'status', CASE WHEN (t + depth) % 11 = 0 THEN json_object('code', 2, 'message', 'boom ' || depth) ELSE json_object() END,
      'attributes', json_array(
        s('http.route', '/items/{id}'), i('http.response.status_code', 200 + (t % 4) * 100),
        d('queue.wait', (t % 17) / 8.0), b('cache.hit', t % 2 = 0),
        json_object('key', 'tags', 'value', json_object('arrayValue', json_object('values',
          json_array(json_object('stringValue', 'a'), json_object('intValue', depth::VARCHAR)))))),
      'events', CASE WHEN depth = 3 THEN json_array(json_object(
        'timeUnixNano', ns(r * 1000 + n * 7 + depth), 'name', 'retry', 'attributes', json_array(i('attempt', t % 3))))
        ELSE json_array() END
    ) ORDER BY n))))))) AS body
FROM span GROUP BY r;

CREATE TABLE logs AS
SELECT r, 1 AS ord, '/v1/logs' AS path, json_object('resourceLogs', json_array(json_object(
  'resource', res(r),
  'scopeLogs', json_array(json_object(
    'scope', json_object('name', 'replay.cassette'),
    'logRecords', to_json(list(json_object(
      'timeUnixNano', ns(r * 1000 + n * 3),
      'observedTimeUnixNano', ns(r * 1000 + n * 3 + 1),
      'severityNumber', 5 + (n % 4) * 4,
      'severityText', CASE n % 4 WHEN 0 THEN 'DEBUG' WHEN 1 THEN 'INFO' WHEN 2 THEN 'WARN' ELSE 'ERROR' END,
      'body', CASE WHEN n % 9 = 0
        THEN json_object('kvlistValue', json_object('values', json_array(s('event', 'checkout'), i('items', n))))
        ELSE json_object('stringValue', 'user ' || (n * 31 % 997) || ' fetched item ' || (r * 50 + n) || ' in ' || (n % 40) || ' ms') END,
      'attributes', json_array(s('thread', 'worker-' || (n % 4)), i('line', 100 + n)),
      'traceId', CASE WHEN n % 5 = 0 THEN md5('t' || (r * 5 + n // 10)) ELSE '' END,
      'spanId', CASE WHEN n % 5 = 0 THEN left(md5('s' || (r * 5 + n // 10) || ':0'), 16) ELSE '' END
    ) ORDER BY n))))))) AS body
FROM range(${reqs}) q(r), range(50) x(n) GROUP BY r;

CREATE TABLE metrics AS
SELECT r, 2 AS ord, '/v1/metrics' AS path, json_object('resourceMetrics', json_array(json_object(
  'resource', res(r),
  'scopeMetrics', json_array(json_object(
    'scope', json_object('name', 'replay.cassette'),
    'metrics', json_array(
      json_object('name', 'process.memory.usage', 'unit', 'By', 'gauge', json_object('dataPoints', json_array(
        json_object('timeUnixNano', ns(r * 1000), 'asInt', (1000000 + r * 4096)::VARCHAR, 'attributes', json_array(s('pool', 'heap'))),
        json_object('timeUnixNano', ns(r * 1000), 'asDouble', r / 7.0, 'attributes', json_array(s('pool', 'ratio')))))),
      json_object('name', 'http.server.requests', 'unit', '1', 'sum', json_object(
        'aggregationTemporality', 2, 'isMonotonic', true, 'dataPoints', json_array(
        json_object('startTimeUnixNano', ns(0), 'timeUnixNano', ns(r * 1000), 'asInt', (r * 17)::VARCHAR,
                    'attributes', json_array(s('http.route', '/items/{id}')))))),
      json_object('name', 'http.server.duration', 'unit', 'ms', 'histogram', json_object(
        'aggregationTemporality', 2, 'dataPoints', json_array(
        json_object('startTimeUnixNano', ns(0), 'timeUnixNano', ns(r * 1000), 'count', (r + 6)::VARCHAR,
                    'sum', r * 12.5, 'min', 1.0, 'max', 90.0 + r,
                    'bucketCounts', json_array('1', '2', (r + 2)::VARCHAR, '1'),
                    'explicitBounds', json_array(5.0, 25.0, 100.0))))))))))) AS body
FROM range(${reqs}) q(r);

COPY (SELECT path, body::JSON AS body FROM (
        SELECT * FROM traces UNION ALL SELECT * FROM logs UNION ALL SELECT * FROM metrics)
      ORDER BY r, ord)
TO '${out}' (FORMAT json);
"
echo "wrote $(wc -l < "$out" | tr -d ' ') requests to $out (base $base)"
