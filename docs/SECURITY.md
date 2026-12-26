# Security contract

The router trusts the local account, its owner-only runtime directory and the provisioned SSH host. It uses a per-run 256-bit random token in memory. A private Unix control socket checks peer UID, the instance lock and configuration identity. A listener on the configured TCP port must also authenticate the health check before the launcher can use it. The router never signals an arbitrary PID. The local account and tools running under it remain a trust boundary.

The system SSH process uses explicit options, batch mode, pinned known hosts and alias, one specified identity, no agent or X11, no inherited SSH config or multiplexing and a private Unix forward. The forward uses `-N`. Separate short-lived SSH probes run a fixed, read-only command for the Qwen lock, active service, invocation ID, main PID, engine child and start times. The HTTP client uses the Unix socket, no environment proxy, no redirects and no automatic replay. Only the router's own SSH child is stopped.

In shared gateway mode, the router uses a dedicated credential, HTTPS and only the private gateway.crt trust anchor. The gateway verifies the owner lock and exposes the pinned model and worker identity. The router validates those fields and forwards the loaded-only guard. The gateway owns admission. Startup diagnostics classify failures without printing the TLS error chain, response bodies or authentication headers.

## Admission

A fresh probe checks the service, owner lock, engine identity, model, context, vision flag, generation, live state and queue. A changed identity or capability latches a failure until a new instance is started. A disconnected stream leaves work uncertain until an idle probe succeeds. The router rejects excess requests promptly. A probe does not reserve a shared server slot.

**Generation requires server-side protection.** The worker must advertise `capabilities.anthropic_loaded_only` with version 2 and header `X-Strata-Loaded-Only` on its internal health endpoint. The capability must include a 32-character lowercase hexadecimal service instance, the positive generation from `/metrics` and `quarantined: false`. The router sends the header once with value `2:<instance>:<generation>` on generation. The server must reject unavailable or replaced engines at admission and during execution without loading or restarting. A health check alone cannot ensure this. A legacy worker might ignore the header, so the router requires the capability before sending Messages. No configuration option bypasses the check. A missing or malformed completion can quarantine the generation. The server must then refuse new work that would reuse uncertain engine state. A successful idle probe alone cannot clear that quarantine.

A compatible count handler renders and tokenizes the prompt without starting the engine. The router allows that route after a successful residency check even if generation is disabled. Discovery and counting are available in this state, and generation readiness is HTTP 503.

## API and data handling

All HTTP routes require the local bearer token or its exact value in `x-api-key`. The router rejects ambiguous authentication, incorrect Host, browser origins, cookies and proxy authentication. Allowed routes are GET `/health`, `/status`, `/v1/models` and POST `/v1/messages`, `/v1/messages/count_tokens`. The POST routes accept the exact optional query `beta=true`. Management routes and raw metrics remain private.

Requests use bounded JSON and a fresh set of upstream headers. Client credentials, tracking headers and request metadata are stripped. Only the named text model and local custom tools are supported. Native message order, tool IDs, tool results and schemas are retained. Streaming forwards bytes incrementally. An incomplete or failed stream terminates without a synthetic success event. Local aggregate statistics omit request text, tool arguments, upstream error text and secrets. Missing token counts remain null.

The launcher clears inherited provider credentials and proxies. Its macOS sandbox limits outbound connections to the configured localhost port and denies common Keychain services and original Claude profile paths. The sandbox is an additional control. An untrusted project or shell tool running as the owner may have other ways to access local resources. Review tool prompts. The isolated CLI may retain its own conversation data on disk.
