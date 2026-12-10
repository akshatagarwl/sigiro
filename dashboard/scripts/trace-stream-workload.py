import argparse
import hashlib
import json
import secrets
import time
import urllib.error
import urllib.request
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--http-port", type=int, default=20995)
parser.add_argument("--otlp-port", type=int, default=20996)
parser.add_argument("--seconds", type=int, default=30)
parser.add_argument("--output", type=Path, required=True)
args = parser.parse_args()
trace_id = secrets.token_hex(16)
root_id = secrets.token_hex(8)
started = time.time_ns()


def attribute(key, value):
    return {"key": key, "value": {"stringValue": value}}


def emit(spans):
    body = {
        "resourceSpans": [{
            "resource": {"attributes": [
                attribute("service.name", "trace-stream-verification")
            ]},
            "scopeSpans": [{
                "scope": {"name": "measured-stream-workload"},
                "spans": spans,
            }],
        }]
    }
    request = urllib.request.Request(
        f"http://127.0.0.1:{args.otlp_port}/v1/traces",
        data=json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        assert response.status == 200


def root(state):
    return {
        "traceId": trace_id,
        "spanId": root_id,
        "name": "Measured streaming workload",
        "startTimeUnixNano": str(started),
        "endTimeUnixNano": str(time.time_ns()),
        "status": {"code": 1},
        "attributes": [attribute("sigiro.trace.state", state)],
    }


emit([root("running")])
args.output.parent.mkdir(parents=True, exist_ok=True)
temporary = args.output.with_suffix(".tmp")
temporary.write_text(json.dumps({"trace": trace_id, "root": root_id}))
temporary.replace(args.output)
for index in range(args.seconds):
    begin = time.time_ns()
    digest = hashlib.pbkdf2_hmac(
        "sha256",
        f"measured operation {index}".encode(),
        b"local-stream-verification",
        100_000,
    ).hex()
    child = {
        "traceId": trace_id,
        "spanId": secrets.token_hex(8),
        "parentSpanId": root_id,
        "name": f"Hash operation {index}",
        "startTimeUnixNano": str(begin),
        "endTimeUnixNano": str(time.time_ns()),
        "status": {"code": 1},
        "attributes": [attribute("operation.output", digest)],
    }
    emit([child, root("running")])
    time.sleep(1)

begin = time.time_ns()
try:
    with urllib.request.urlopen(
        f"http://127.0.0.1:{args.http_port}/does-not-exist", timeout=10
    ) as response:
        raise AssertionError(f"Expected 404, received {response.status}")
except urllib.error.HTTPError as error:
    emit([{
        "traceId": trace_id,
        "spanId": secrets.token_hex(8),
        "parentSpanId": root_id,
        "name": "GET /does-not-exist",
        "startTimeUnixNano": str(begin),
        "endTimeUnixNano": str(time.time_ns()),
        "status": {"code": 2, "message": str(error)},
    }])
emit([root("completed")])
print(json.dumps({"trace": trace_id, "root": root_id, "state": "completed"}))
