# llm-router v0.1.0

An experimental Rust router for a resident Swift Qwen4 35B-A3B worker. It exposes a small authenticated subset of the Anthropic Messages API on IPv4 loopback. It supports token counting, streaming, local tool calls and tool results. The optional macOS launcher runs Claude Code in a separate terminal profile.

**Before installing**, check the [server requirements](docs/LOADED-ONLY.md). Generation requires a compatible Strata deployment with the loaded-only v2 guard. A standard Messages endpoint alone is insufficient. The server, model and gateway are external dependencies. The router has no cloud fallback.

The offline suite uses synthetic services. A separate CLI exercise used scripted replies for an edit, test and follow-up. Live Qwen4 coding remains unverified. Anthropic does not support routing Claude Code to non-Claude models. The launcher is for the terminal only.

## Build and install

Use Rust 1.101, rustfmt and Clippy. The tests require Python 3.9+ and the OpenSSL command-line tool for disposable TLS certificates. On Apple Silicon, use a native terminal and native Command Line Tools. The runtime needs system OpenSSH. Claude Code and macOS sandbox-exec are required only for the launcher.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release
file "${CARGO_TARGET_DIR:-target}/release/llm-router"
```

For a fresh installation with neither command nor configuration present, run the following in the checkout. Use the release directory reported by the build if it differs from the default.

```sh
umask 077
mkdir -p ~/.local/bin ~/.config
mkdir -m 700 ~/.config/llm-router
cp -n examples/config.toml ~/.config/llm-router/config.toml
chmod 600 ~/.config/llm-router/config.toml
install -m 700 "${CARGO_TARGET_DIR:-target}/release/llm-router" ~/.local/bin/llm-router
ln -s llm-router ~/.local/bin/claude-local
```

Replace the four SSH placeholders in the private TOML using your verified SSH configuration. Use literal absolute paths, the exact destination and the pinned host-key alias. Both files must be owner-only. Keep private values outside the checkout. The config parent must be owner-only and the runtime socket path must fit the platform's Unix socket limit.

## Migrating an existing installation

Use the new launcher name `claude-local` and update the model label to `Swift Qwen4 · Local`. In your private configuration, set `service_unit` to the actual worker unit. For SSH, set `lock_path` to the absolute path of the worker lock. For HTTPS, set both queue headers to the names used by your gateway. The names must begin with `X-` and end in `-Queue-Seconds` and `-Queue-Ms` respectively. The example names are placeholders. Check the configuration before starting the router. Existing isolated settings with a different label require a matching label update in the isolated profile only.

## First run

Run `~/.local/bin/llm-router check` and then `~/.local/bin/llm-router serve`. In another terminal run `~/.local/bin/llm-router diagnose`. Confirm readiness and counting before launching `~/.local/bin/claude-local` in a disposable project. See the [CLI prerequisites](docs/CLAUDE.md). Use Ctrl-C in the server terminal to stop it.

## Commands

| Command | Behavior |
| --- | --- |
| `llm-router check` | Validate locally without network access. |
| `llm-router serve` | Run in the foreground. Ctrl-C requests shutdown. |
| `llm-router diagnose` | Check readiness, discover the model and count a fixed synthetic message through a running instance. |
| `claude-local` | Check or start a shared router and launch isolated Claude Code only if ready. |
| `claude-local status` | Report status and aggregates without starting a router or tunnel. |
| `claude-local stop` | Stop the verified instance when idle. Repeat safely when stopped. |
| `claude-local stop --cancel` | Explicitly cancel active local work and stop. |

Use `~/.local/bin/` before the command if needed. The router accepts `--config /absolute/path` before its subcommand. The launcher uses only the default configuration. An instance started by the launcher remains available for other clients until explicitly stopped. Closing one client leaves the shared instance running.

## Shared gateway mode

Use this mode only after the gateway and worker advertise the [loaded-only v2 contract](docs/LOADED-ONLY.md). Replace the entire SSH table in the private configuration with the following table. Set the source commit to the full 40-character revision running on the worker. Use exactly one transport.

```toml
[gateway]
service_unit = "strata-qwen.service"
queue_seconds_header = "X-Example-Queue-Seconds"
queue_ms_header = "X-Example-Queue-Ms"
ip = "192.0.2.1" # Replace with your gateway IPv4 address
source_commit = "<approved Strata commit>"
queue_seconds = 300
```

Set `limits.body_bytes` to 2097152 or less. Next to the configuration, install the verified gateway certificate as `gateway.crt` and the dedicated 64-hex-character credential as `gateway.key`. Both files must be owner-only. The endpoint uses HTTPS on port 443 at the configured IP. The example address is reserved for documentation. The router uses only the configured trust anchor, refuses redirects and retries, and keeps the gateway credential out of the Claude process. On macOS the gateway must present a server certificate with the endpoint IP in its subject alternative names and the serverAuth extended key usage. For a signed leaf, keep the verified issuer in gateway.crt. Stop the router before rotating a credential or changing the pinned revision.

The gateway authorizes Qwen4 Messages, count_tokens and capability discovery. It owns generation admission across clients. Counting remains independent. A busy worker is eligible for queueing. The router sends the validated engine instance and generation on every Messages request. A changed identity requires operator verification. Direct SSH mode retains its original idle checks and single-request limit.

The gateway enforces `queue_seconds` from 1 to 1800. The router bounds the initial exchange by the sum of the queue and first-response limits. After headers arrive it subtracts the gateway's reported queue time and enforces the remaining first-response and streaming budgets. The gateway has an independent 1800-second upstream ceiling. `in_flight = 1` remains the required direct-mode setting. Gateway mode permits concurrent submissions within the router's connection limit.

## Limits

The SSH example binds IPv4 loopback port 18085. Its fixed destination is Swift Qwen4 at remote loopback port 18082. The native count plus reserved output must fit 196,608 tokens. Generation accepts 1–49,152 output tokens. In SSH mode the router admits one local request at a time and checks for an idle engine and an empty queue.

| Setting | Range | Default example |
| --- | --- | --- |
| body_bytes | 1,024–16,777,216 | 8 MiB |
| in_flight | 1 | 1 |
| connect_seconds | 1–30 | 8 |
| first_seconds | 1–600 | 120 |
| idle_seconds | 1–300 | 60 |
| total_seconds | 1–7,200, at least first and idle | 1,800 |
| shutdown_seconds | 1–60 | 10 |

The first-response budget includes request intake, probes, counting and upstream response headers. For streaming, the first event shares that budget. Idle time limits upstream reads. Total time bounds stream polling. A stalled downstream reader applies backpressure.

[Claude Code integration](docs/CLAUDE.md) · [Security](docs/SECURITY.md) · [Troubleshooting and rollback](docs/OPERATIONS.md)

## License

Licensed under the [MIT License](LICENSE). Dependencies retain their own licenses.
