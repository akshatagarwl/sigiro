---
title: Telemetry table columns
description: Current DuckDB column names, types, units, and pre-1.0 compatibility limits.
sidebar:
  order: 4
---

These are the seven queryable `sigiro_*` tables created by `src/schema.rs`. Types are DuckDB SQL types; `NOT NULL` is shown where declared. `lake.` qualification and bare table names are both used in queries. This is a reference for the **current** schema, not an API for discovering columns at runtime.

**Pre-1.0 compatibility:** column names, types, and JSON shapes may change before 1.0. This page does not promise stable on-disk DuckLake/Parquet formats, automatic in-place upgrades, or downgrade support. Storage-format validation and upgrade policy are not defined yet. To list a table's current columns, run `DESCRIBE sigiro_spans` (or any other table) through `/v1/query`.

Every point in time (`timestamp`, `end_timestamp`, `observed_timestamp`, and metric `start_timestamp`) is a `TIMESTAMPTZ` at microsecond precision, so any two compare and subtract without a cast, and so does `now()`. Every query runs in the UTC time zone, on a self-hosted server and in the cloud alike. Bound them with `now() - INTERVAL 1 HOUR`, `TIMESTAMP '2026-01-01 00:00:00'` (read as UTC) or `make_timestamptz(<microseconds>)`, not a bare integer. Lengths of time (span `duration`, and an interval such as `end_timestamp - timestamp`) are **microseconds**, converted from OTLP nanoseconds; `/v1/query` returns timestamps as microseconds since the Unix epoch and intervals as microseconds. `events_json` and `exemplars_json` contain nested `time_unix_nano` fields that remain **nanoseconds**. Metric values and histogram bounds use the producer's `metric_unit`, not a fixed Sigiro unit; profile values use `unit`. A producer that sends no start time gets `1970-01-01 00:00:00`.

Attributes and JSON arrays are stored as **`VARCHAR` containing JSON**, not native JSON columns, exactly as the producer sent them; use `json_extract_string(column, 'key')` for attribute keys. Keys depend on the sender and are not enumerated here; `GET /v1/services/{name}` lists the keys one service sends. A nullable DDL declaration does not mean every current ingest path writes null.

**Retries.** OTLP delivers at least once: an exporter that gets no reply resends the request. A request identical to one committed in the last 24 hours (same signal, same decompressed body) is acknowledged and not stored again, across restarts too. Telemetry that arrives twice in different requests is stored twice, so `count(*)` can include it; the trace endpoint and the dashboard's trace view show each `span_id` once.

`otel_semconv_attr(column, 'key')` reads `key`, or an older OpenTelemetry name for it when the rename kept its meaning and type: `otel_semconv_attr(span_attributes, 'http.response.status_code')` also finds `http.status_code`. Renames that change a unit or meaning are never merged.

## `otel_semconv`

The OpenTelemetry semantic conventions (registry and schema renames) the server was built with, one row per attribute or metric name. Read-only.

| Column            | Type      | Meaning                                                                 |
| ----------------- | --------- | ----------------------------------------------------------------------- |
| `kind`            | `VARCHAR` | `attribute` or `metric`.                                                |
| `name`            | `VARCHAR` | Attribute key or metric name.                                           |
| `type`            | `VARCHAR` | Attribute value type (`string`, `int`, `double`, `boolean`, arrays).    |
| `unit`            | `VARCHAR` | Metric unit.                                                            |
| `instrument`      | `VARCHAR` | Metric instrument (`counter`, `histogram`, `updowncounter`, `gauge`).   |
| `stability`       | `VARCHAR` | `stable`, `development`, and so on.                                     |
| `brief`           | `VARCHAR` | First line of the definition.                                           |
| `deprecated`      | `VARCHAR` | Why it is deprecated, such as `renamed`.                                |
| `renamed_to`      | `VARCHAR` | Its current name, when renamed.                                         |
| `caveat`          | `VARCHAR` | Why old and new values are not interchangeable, when they are not.      |
| `semconv_version` | `VARCHAR` | The semantic conventions release.                                       |

## `sigiro_spans`

| Column                     | Type                 | Unit         | Meaning                            |
| -------------------------- | -------------------- | ------------ | ---------------------------------- |
| `timestamp`                | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.          |
| `end_timestamp`            | `TIMESTAMP NOT NULL` | µs precision | Span end time.                     |
| `duration`                 | `BIGINT NOT NULL`    | µs           | Span elapsed time.                 |
| `trace_id`                 | `VARCHAR`            | —            | Trace ID (hex text).               |
| `span_id`                  | `VARCHAR`            | —            | Span ID (hex text).                |
| `parent_span_id`           | `VARCHAR`            | —            | Parent span ID (hex text).         |
| `trace_state`              | `VARCHAR`            | —            | W3C trace state.                   |
| `service_name`             | `VARCHAR NOT NULL`   | —            | OTel resource service.name.        |
| `service_namespace`        | `VARCHAR`            | —            | OTel resource service.namespace.   |
| `service_instance_id`      | `VARCHAR`            | —            | OTel resource service.instance.id. |
| `span_name`                | `VARCHAR NOT NULL`   | —            | Span operation name.               |
| `span_kind`                | `INTEGER NOT NULL`   | —            | OTLP span kind enum.               |
| `status_code`              | `INTEGER NOT NULL`   | —            | OTLP status code enum.             |
| `status_message`           | `VARCHAR`            | —            | Span status message.               |
| `resource_attributes`      | `VARCHAR`            | —            | Resource attributes as JSON text.  |
| `scope_name`               | `VARCHAR`            | —            | Instrumentation scope name.        |
| `scope_version`            | `VARCHAR`            | —            | Instrumentation scope version.     |
| `scope_attributes`         | `VARCHAR`            | —            | Scope attributes as JSON text.     |
| `span_attributes`          | `VARCHAR`            | —            | Span attributes as JSON text.      |
| `events_json`              | `VARCHAR`            | —            | Span events as JSON array text.    |
| `links_json`               | `VARCHAR`            | —            | Span links as JSON array text.     |
| `dropped_attributes_count` | `INTEGER`            | count        | Dropped span attribute count.      |
| `dropped_events_count`     | `INTEGER`            | count        | Dropped span event count.          |
| `dropped_links_count`      | `INTEGER`            | count        | Dropped span link count.           |
| `flags`                    | `INTEGER`            | —            | OTLP flags bitfield.               |

## `sigiro_logs`

| Column                | Type                 | Unit         | Meaning                                      |
| --------------------- | -------------------- | ------------ | -------------------------------------------- |
| `timestamp`           | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.                    |
| `observed_timestamp`  | `TIMESTAMP NOT NULL` | µs precision | Log observation time.                        |
| `trace_id`            | `VARCHAR`            | —            | Trace ID (hex text).                         |
| `span_id`             | `VARCHAR`            | —            | Span ID (hex text).                          |
| `event_name`          | `VARCHAR`            | —            | Log event name.                              |
| `service_name`        | `VARCHAR NOT NULL`   | —            | OTel resource service.name.                  |
| `service_namespace`   | `VARCHAR`            | —            | OTel resource service.namespace.             |
| `service_instance_id` | `VARCHAR`            | —            | OTel resource service.instance.id.           |
| `severity_number`     | `INTEGER NOT NULL`   | —            | OTLP severity number.                        |
| `severity_text`       | `VARCHAR NOT NULL`   | —            | Severity label.                              |
| `body`                | `VARCHAR`            | —            | Log body as text.                            |
| `resource_attributes` | `VARCHAR`            | —            | Resource attributes as JSON text.            |
| `scope_name`          | `VARCHAR`            | —            | Instrumentation scope name.                  |
| `scope_version`       | `VARCHAR`            | —            | Instrumentation scope version.               |
| `scope_attributes`    | `VARCHAR`            | —            | Scope attributes as JSON text.               |
| `log_attributes`      | `VARCHAR`            | —            | Log attributes as JSON text.                 |
| `template_id`         | `UBIGINT`            | —            | DRAIN log-template hash.                     |
| `template_values`     | `VARCHAR`            | —            | Original variable tokens as JSON array text. |
| `template_text`       | `VARCHAR`            | —            | DRAIN-classified log template.               |

## `sigiro_metrics_gauge`

| Column                | Type                 | Unit         | Meaning                               |
| --------------------- | -------------------- | ------------ | ------------------------------------- |
| `timestamp`           | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.             |
| `start_timestamp`     | `TIMESTAMP`          | µs precision | Metric data-point start time.         |
| `metric_name`         | `VARCHAR NOT NULL`   | —            | Metric name.                          |
| `metric_description`  | `VARCHAR`            | —            | Metric description.                   |
| `metric_unit`         | `VARCHAR`            | —            | Unit supplied by the metric producer. |
| `value`               | `DOUBLE NOT NULL`    | metric_unit  | Gauge data-point value.               |
| `service_name`        | `VARCHAR NOT NULL`   | —            | OTel resource service.name.           |
| `service_namespace`   | `VARCHAR`            | —            | OTel resource service.namespace.      |
| `service_instance_id` | `VARCHAR`            | —            | OTel resource service.instance.id.    |
| `resource_attributes` | `VARCHAR`            | —            | Resource attributes as JSON text.     |
| `scope_name`          | `VARCHAR`            | —            | Instrumentation scope name.           |
| `scope_version`       | `VARCHAR`            | —            | Instrumentation scope version.        |
| `scope_attributes`    | `VARCHAR`            | —            | Scope attributes as JSON text.        |
| `metric_attributes`   | `VARCHAR`            | —            | Data-point attributes as JSON text.   |
| `flags`               | `INTEGER`            | —            | OTLP flags bitfield.                  |
| `exemplars_json`      | `VARCHAR`            | —            | Exemplars as JSON array text.         |

## `sigiro_metrics_sum`

| Column                    | Type                 | Unit         | Meaning                               |
| ------------------------- | -------------------- | ------------ | ------------------------------------- |
| `timestamp`               | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.             |
| `start_timestamp`         | `TIMESTAMP`          | µs precision | Metric data-point start time.         |
| `metric_name`             | `VARCHAR NOT NULL`   | —            | Metric name.                          |
| `metric_description`      | `VARCHAR`            | —            | Metric description.                   |
| `metric_unit`             | `VARCHAR`            | —            | Unit supplied by the metric producer. |
| `value`                   | `DOUBLE NOT NULL`    | metric_unit  | Sum data-point value.                 |
| `service_name`            | `VARCHAR NOT NULL`   | —            | OTel resource service.name.           |
| `service_namespace`       | `VARCHAR`            | —            | OTel resource service.namespace.      |
| `service_instance_id`     | `VARCHAR`            | —            | OTel resource service.instance.id.    |
| `resource_attributes`     | `VARCHAR`            | —            | Resource attributes as JSON text.     |
| `scope_name`              | `VARCHAR`            | —            | Instrumentation scope name.           |
| `scope_version`           | `VARCHAR`            | —            | Instrumentation scope version.        |
| `scope_attributes`        | `VARCHAR`            | —            | Scope attributes as JSON text.        |
| `metric_attributes`       | `VARCHAR`            | —            | Data-point attributes as JSON text.   |
| `flags`                   | `INTEGER`            | —            | OTLP flags bitfield.                  |
| `exemplars_json`          | `VARCHAR`            | —            | Exemplars as JSON array text.         |
| `aggregation_temporality` | `INTEGER NOT NULL`   | —            | OTLP aggregation temporality enum.    |
| `is_monotonic`            | `BOOLEAN NOT NULL`   | —            | Whether the sum is monotonic.         |

## `sigiro_metrics_histogram`

| Column                    | Type                 | Unit         | Meaning                                                  |
| ------------------------- | -------------------- | ------------ | -------------------------------------------------------- |
| `timestamp`               | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.                                |
| `start_timestamp`         | `TIMESTAMP`          | µs precision | Metric data-point start time.                            |
| `metric_name`             | `VARCHAR NOT NULL`   | —            | Metric name.                                             |
| `metric_description`      | `VARCHAR`            | —            | Metric description.                                      |
| `metric_unit`             | `VARCHAR`            | —            | Unit supplied by the metric producer.                    |
| `count`                   | `BIGINT NOT NULL`    | samples      | Number of samples.                                       |
| `sum`                     | `DOUBLE`             | metric_unit  | Sum of recorded values.                                  |
| `min`                     | `DOUBLE`             | metric_unit  | Minimum recorded value.                                  |
| `max`                     | `DOUBLE`             | metric_unit  | Maximum recorded value.                                  |
| `bucket_counts`           | `VARCHAR NOT NULL`   | samples      | Explicit histogram bucket counts as JSON array text.     |
| `explicit_bounds`         | `VARCHAR NOT NULL`   | metric_unit  | Explicit histogram bucket boundaries as JSON array text. |
| `service_name`            | `VARCHAR NOT NULL`   | —            | OTel resource service.name.                              |
| `service_namespace`       | `VARCHAR`            | —            | OTel resource service.namespace.                         |
| `service_instance_id`     | `VARCHAR`            | —            | OTel resource service.instance.id.                       |
| `resource_attributes`     | `VARCHAR`            | —            | Resource attributes as JSON text.                        |
| `scope_name`              | `VARCHAR`            | —            | Instrumentation scope name.                              |
| `scope_version`           | `VARCHAR`            | —            | Instrumentation scope version.                           |
| `scope_attributes`        | `VARCHAR`            | —            | Scope attributes as JSON text.                           |
| `metric_attributes`       | `VARCHAR`            | —            | Data-point attributes as JSON text.                      |
| `flags`                   | `INTEGER`            | —            | OTLP flags bitfield.                                     |
| `exemplars_json`          | `VARCHAR`            | —            | Exemplars as JSON array text.                            |
| `aggregation_temporality` | `INTEGER NOT NULL`   | —            | OTLP aggregation temporality enum.                       |

## `sigiro_metrics_exp_histogram`

| Column                    | Type                 | Unit         | Meaning                                    |
| ------------------------- | -------------------- | ------------ | ------------------------------------------ |
| `timestamp`               | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.                  |
| `start_timestamp`         | `TIMESTAMP`          | µs precision | Metric data-point start time.              |
| `metric_name`             | `VARCHAR NOT NULL`   | —            | Metric name.                               |
| `metric_description`      | `VARCHAR`            | —            | Metric description.                        |
| `metric_unit`             | `VARCHAR`            | —            | Unit supplied by the metric producer.      |
| `count`                   | `BIGINT NOT NULL`    | samples      | Number of samples.                         |
| `sum`                     | `DOUBLE`             | metric_unit  | Sum of recorded values.                    |
| `min`                     | `DOUBLE`             | metric_unit  | Minimum recorded value.                    |
| `max`                     | `DOUBLE`             | metric_unit  | Maximum recorded value.                    |
| `scale`                   | `INTEGER NOT NULL`   | —            | Exponential histogram scale.               |
| `zero_count`              | `BIGINT NOT NULL`    | samples      | Count in zero bucket.                      |
| `zero_threshold`          | `DOUBLE`             | metric_unit  | Zero-bucket threshold.                     |
| `positive_offset`         | `INTEGER`            | —            | Positive bucket index offset.              |
| `positive_bucket_counts`  | `VARCHAR`            | samples      | Positive bucket counts as JSON array text. |
| `negative_offset`         | `INTEGER`            | —            | Negative bucket index offset.              |
| `negative_bucket_counts`  | `VARCHAR`            | samples      | Negative bucket counts as JSON array text. |
| `service_name`            | `VARCHAR NOT NULL`   | —            | OTel resource service.name.                |
| `service_namespace`       | `VARCHAR`            | —            | OTel resource service.namespace.           |
| `service_instance_id`     | `VARCHAR`            | —            | OTel resource service.instance.id.         |
| `resource_attributes`     | `VARCHAR`            | —            | Resource attributes as JSON text.          |
| `scope_name`              | `VARCHAR`            | —            | Instrumentation scope name.                |
| `scope_version`           | `VARCHAR`            | —            | Instrumentation scope version.             |
| `scope_attributes`        | `VARCHAR`            | —            | Scope attributes as JSON text.             |
| `metric_attributes`       | `VARCHAR`            | —            | Data-point attributes as JSON text.        |
| `flags`                   | `INTEGER`            | —            | OTLP flags bitfield.                       |
| `exemplars_json`          | `VARCHAR`            | —            | Exemplars as JSON array text.              |
| `aggregation_temporality` | `INTEGER NOT NULL`   | —            | OTLP aggregation temporality enum.         |

## `sigiro_profiles`

| Column                | Type                 | Unit         | Meaning                           |
| --------------------- | -------------------- | ------------ | --------------------------------- |
| `profile_id`          | `VARCHAR`            | —            | Profile ID.                       |
| `trace_id`            | `VARCHAR`            | —            | Trace ID (hex text).              |
| `span_id`             | `VARCHAR`            | —            | Span ID (hex text).               |
| `service_name`        | `VARCHAR NOT NULL`   | —            | OTel resource service.name.       |
| `timestamp`           | `TIMESTAMP NOT NULL` | µs precision | Event or data-point time.         |
| `profile_type`        | `VARCHAR`            | —            | Profile sample type.              |
| `stack_trace`         | `VARCHAR[]`          | —            | Resolved stack frames in order.   |
| `value`               | `BIGINT`             | unit         | Sample value for this value type. |
| `unit`                | `VARCHAR`            | —            | Unit of the profile sample type.  |
| `resource_attributes` | `VARCHAR`            | —            | Resource attributes as JSON text. |
