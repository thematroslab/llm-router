# Claude Code integration

Use the existing terminal CLI from a clean, disposable directory first. The launcher resolves the installed CLI independently from `~/.local/bin/claude` and currently requires the verified 2.1.358 installation layout. Claude Desktop shares provider settings and filters model discovery. This integration is for the terminal only. Anthropic does not officially support non-Claude inference in Claude Code.

The launcher uses a private home under `~/.config/llm-router/profile`. Its `CLAUDE_CONFIG_DIR` is the nested `.claude` directory. The launcher creates isolated settings and rejects changes to those settings. History and project trust belong to this profile. The launcher clears inherited variables, allows selected terminal and temporary-directory settings, and sets its own model and token environment. It selects user settings only, disables hooks, requires strict MCP configuration and uses the default permission mode. Managed settings detected at supported filesystem locations block launch. The launcher accepts no arbitrary Claude flags.

The picker replaces built-ins with **Swift Qwen4 · Local**. The session, background aliases and subagent model use `swift-qwen4-35b-a3b`. The base URL is the loopback origin without `/v1`. The token is local and per router run. The requested context is 196,608, output is 32,000 and auto-compaction window is 140,000. The launcher disables 1M context, experimental betas, structured outputs, automatic terminal titles, nonessential traffic, updates and telemetry. The router independently enforces model and token limits.

## Offline compatibility check

Claude Code 2.1.358 sends `output_config.effort = high` and can insert a text-only system turn within the conversation. The router maps the default effort to adaptive thinking for Swift Qwen4, preserving any explicit thinking mode. It converts a late system string to a user turn in place, matching Strata's renderer. Both counting and generation use the same normalized request. Other output configurations, leading system turns and system tool blocks are rejected.

The opt-in fixture needs the verified local Strata candidate, the gateway module, its Python dependencies and the Qwen4 template. Use a native interactive terminal with the Rust toolchain installed. Set PYTHONPATH to the local Strata and dependency directories.

```sh
python3 -S -B tests/fixtures/real_cli.py /path/to/strata-gateway.py /path/to/qwen4/chat_template.jinja
```

Trust only the newly created temporary project. First request a short text reply. Then ask the CLI to read arithmetic.py, correct the addition bug and run the test. Approve only the single edit and the exact local test command shown. Ask a follow-up about the corrected sum and exit. The fixture verifies six streams, matching count and generation bodies, three tool continuations, the file edit, and a separate test run. The engine scripts the replies, so this checks the CLI and protocol rather than model reasoning.

## Acceptance on a compatible worker

Confirm the loaded-only contract and the worker baseline before using real content. Start with a scratch directory containing synthetic files, no plugins, hooks or MCP servers. Run `claude-local` and inspect `/status`, `/model` and `/context`. Verify the effective context, model and requested output against the router. If the CLI requests sign-in, changes providers, ignores local auth or rejects the model, exit. Keep the normal permission prompts.

Ask the model to read a tiny file, edit a known value and run a deterministic test. Independently inspect the diff and run the test. Ask a follow-up about the edit. Check a sequential subagent if supported. Verify a bounded cancellation and slot release before stopping the router. The real CLI path remains unverified on the inspected deployment.

## Future local and cloud selection
