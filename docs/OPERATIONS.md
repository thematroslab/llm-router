# Troubleshooting and rollback

- **Invalid configuration** — Check the sample schema and the permissions of the private directory, TOML, identity and known-hosts file. The router refuses relative paths, aliases, additional models and unrecognized settings.
- **SSH unavailable** — Verify the approved server destination, host alias and pinned known-hosts file. Confirm Unix socket forwarding is supported. A missing lock, failed service probe or unavailable engine also blocks startup. Keep verification enabled.
- **Gateway TLS handshake failed** — Verify the owner-only gateway.crt against the approved issuer fingerprint. Check the server certificate's validity, chain, IP subject alternative name and serverAuth extended key usage. A self-signed CA without serverAuth can fail when used directly as the server certificate on macOS. Keep verification enabled.
- **Gateway authorization denied** — Verify the dedicated gateway.key and its scope. For a capability or worker mismatch, check the deployed gateway version, approved revision and loaded-only guard. Startup reports fixed error messages without upstream text or credentials.
- **Port occupied or instance running** — Use `claude-local status`. Resolve the conflict through the owner of the existing listener. The router does not kill processes based on PID files.
- **HTTP 503 or loaded-only failure** — Check the actual server capability and the worker identity. Some workers can load on a Messages request. Leave generation disabled until the owner separately verifies a deployment with atomic loaded-only admission. The router has no model management command.
- **HTTP 429** — Wait for the request or queue to clear. Direct mode accepts one request and requires an idle worker. After a disconnect, use `claude-local status` to verify idle state.
- **Prompt too long** — Reduce the input or requested output. The router counts the template and tools using Strata. Claude Code owns compaction.
- **Broken stream** — Check transport status and the first-response, inactivity and total budgets. A later request can reconnect after verifying the same worker. The router does not replay generation.
- **CLI blocked** — Check the installed version, managed settings and isolated profile. Keep the ordinary account separate. If the CLI requires a real account, exit.

## Rollback

Run `~/.local/bin/claude-local stop` and confirm the stopped status. Wait for active work or explicitly choose `--cancel`. Verify that the configured loopback port and the two runtime sockets are free. Remove the new symlink and executable only after confirming their ownership. Move the private TOML to an owner-only backup outside the checkout. Preserve the isolated profile and history.

```sh
rm ~/.local/bin/claude-local ~/.local/bin/llm-router
mv -i ~/.config/llm-router/config.toml ~/.config/llm-router/config.toml.saved
```

The empty instance lock is reusable. No startup daemon, shell configuration or shared Claude setting is required.
