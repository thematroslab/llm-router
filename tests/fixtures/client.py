"""Synthetic foreground, background and subagent calls through the isolated launcher."""
import http.client
import json
import os
from pathlib import Path
import sys
from urllib.parse import urlsplit

env = os.environ
assert not any(k in env for k in ("ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN", "HTTPS_PROXY",
                                  "AWS_PROFILE", "OTEL_EXPORTER_OTLP_ENDPOINT"))
assert env["CLAUDE_CONFIG_DIR"] == str(Path.home() / ".claude")
url = urlsplit(env["ANTHROPIC_BASE_URL"])
assert url.scheme == "http" and url.hostname == "127.0.0.1"
assert env["ANTHROPIC_MODEL"] == "swift-qwen4-35b-a3b"
assert "--permission-mode" in sys.argv and "default" in sys.argv
assert "--strict-mcp-config" in sys.argv
assert env["CLAUDE_CODE_MAX_RETRIES"] == "0"

def send(key, messages, stream=False):
    body = {"model": env[key], "messages": messages, "stream": stream, "max_tokens": 128,
            "tools": [{"name": "read", "input_schema": {"type": "object",
                       "properties": {"path": {"type": "string"}}}}]}
    conn = http.client.HTTPConnection(url.hostname, url.port, timeout=20)
    conn.request("POST", "/v1/messages?beta=true", json.dumps(body),
                 {"Authorization": "Bearer " + env["ANTHROPIC_AUTH_TOKEN"],
                  "Content-Type": "application/json", "X-Account-ID": "private-marker"})
    response = conn.getresponse()
    assert response.status == 200, response.status
    data = response.read()
    conn.close()
    if stream:
        assert b"event: message_stop" in data
        return [json.loads(line[6:]) for line in data.splitlines() if line.startswith(b"data: ")]
    return json.loads(data)

history = [{"role": "user", "content": "synthetic-prompt-marker"}]
events = send("ANTHROPIC_MODEL", history, True)
tool = next(e["content_block"] for e in events if e["type"] == "content_block_start"
            and e["content_block"]["type"] == "tool_use")
parts = [e["delta"]["partial_json"] for e in events if e["type"] == "content_block_delta"
         and e["delta"]["type"] == "input_json_delta"]
if parts:
    tool["input"] = json.loads("".join(parts))
assert tool["name"] == "read" and tool["input"] == {"path": "synthetic.txt"}
history.append({"role": "assistant", "content": [tool]})
history.append({"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool["id"],
                "content": Path("synthetic.txt").read_text()}]})
assert send("ANTHROPIC_MODEL", history)["content"][-1]["text"] == "accepted"
for key in ("ANTHROPIC_SMALL_FAST_MODEL", "CLAUDE_CODE_SUBAGENT_MODEL"):
    assert send(key, history)["model"] == env["ANTHROPIC_MODEL"]
