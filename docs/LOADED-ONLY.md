# Loaded-only admission v2

The direct client requires a server that supports a guarded native Anthropic Messages request. The router refuses generation without this contract. The following requirements describe the external deployment expected by this client.

## Wire contract

A compatible worker returns the following entry under `capabilities` in its private `GET /health` response. The service instance changes on every service initialization. The engine generation changes on each engine start within the service.

```json
{
  "anthropic_loaded_only": {
    "version": 2,
    "header": "X-Strata-Loaded-Only",
    "instance": "0123456789abcdef0123456789abcdef",
    "generation": 1,
    "quarantined": false
  }
}
```

The router requires a resident text engine, a matching model and context, the owner lock, the expected service and engine process identities and an idle worker. The capability generation must agree with the private metrics generation. It sends exactly one `X-Strata-Loaded-Only: 2:0123456789abcdef0123456789abcdef:1` on each generation. The final probe supplies both values. Native counting uses no guard header. The router constructs the header itself and ignores any client-provided value.

The server checks identity at submission, queued admission, internal retries and engine writes. A new service can have generation 1 again, so checking the generation alone is insufficient. An absent guard on ordinary requests retains upstream behavior. Malformed or repeated guards return 400. A stale identity or unavailable engine returns 503 before streaming, or a stream error once streaming begins. The client never replays a failed request. The guard protects a single text engine including batch slots. Vision, replica, split and multi-engine configurations are outside scope.

A guarded request with uncertain completion must leave the engine quarantined and unavailable for reuse. The operator must inspect the service before recovery. The guard does not protect against unrelated clients or an independent engine crash.

## Deployment prerequisites

Direct mode requires Linux with systemd, a readable file at the configured lock path containing qwen, an active configured service with one strata-host child, and loopback port 18082. The SSH account needs permission for the read-only probe and Unix socket forwarding. See the probe and health checks in [transport.rs](../src/transport.rs) and the [synthetic responses](../tests/fixtures/ssh.py).

Gateway mode requires the authenticated gateway protocol. GET /models/capabilities?model=swift-qwen4-35b-a3b must report schema 1, runtime strata, model identity, a 2 MiB body limit, the guard above at the top level and active_worker with the pinned source commit, PID, unit, context and bounded_reasoning_version 1. The configured queue request header carries the wait limit in seconds. The response header reports elapsed queue time in milliseconds. The gateway must preserve the guard through queue admission and support cancellation. See the [TLS fixture](../tests/fixtures/gateway_tls.py) for response shapes.

## Offline reproduction

Use the separately staged, reviewed Strata candidate and its pinned local Python environment. These variables are test inputs only. The production binary has no test-backend option. From the isolated router checkout run the standard Cargo checks, then the opt-in integration tests.

```sh
LLM_ROUTER_STRATA_SOURCE=/absolute/path/to/candidate/terminal \
LLM_ROUTER_STRATA_PYTHON=/absolute/path/to/venv/bin/python \
cargo test --locked --workspace candidate_ -- --ignored --test-threads=1
```

The tests use fake SSH, a private Unix socket, the real candidate HTTP handler, scripted engines and a fake CLI. The three-slot fixture uses Strata's simulated batch process. The fake CLI exercises a tool-result continuation and the background and subagent model variables. It does not start the installed Claude CLI. Tests cover a service replacement with the same generation, an engine generation change, client disconnect and slot release. Separate Strata tests exercise delayed and missing acknowledgements and malformed completion.
