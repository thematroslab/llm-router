#!/usr/bin/env python3
"""Fake SSH and Strata. Only serves a temporary Unix socket."""
import json
import os
import socketserver
import sys
import time
from http.server import BaseHTTPRequestHandler
from pathlib import Path

root = Path(__file__).parent
mode = (root / "mode").read_text()
model = "swift-qwen4-35b-a3b"
header = "X-Strata-Loaded-Only"
assert "-oStrictHostKeyChecking=yes" in sys.argv
assert "-oIdentityAgent=none" in sys.argv
assert "-F" in sys.argv and "/dev/null" in sys.argv
assert "ANTHROPIC_AUTH_TOKEN" not in os.environ
if mode == "refused":
    sys.exit(255)
if "-N" not in sys.argv:
    assert "unit='strata-qwen.service'" in sys.argv[-1]
    assert "lock='/etc/strata/model-lock'" in sys.argv[-1]
    if mode == "unlocked":
        sys.exit(1)
    print("InvocationID=" + ("b" if mode == "restart" else "a") * 32)
    print("MainPID=12\nExecMainStartTimestamp=now\nNRestarts=0")
    print("12 now\n13 now strata-host")
    sys.exit(0)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, data, code=200):
        payload = json.dumps(data).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        state = (root / "mode").read_text()
        info = dict(model="wrong" if state == "wrong" else model,
                    images=False, max_context=196608)
        if self.path == "/health":
            cap = {"anthropic_loaded_only": {
                "header": header, "version": 1 if state == "legacy" else 2,
                "instance": "b" * 32 if state == "replacement" else "a" * 32,
                "generation": 2 if state in ("changed", "stale") else 1,
                "quarantined": state == "quarantined",
            }}
            self.reply(dict(info, status="ok", loaded=state != "sleep",
                            capabilities={} if state == "unguarded" else cap))
        elif self.path == "/metrics":
            self.reply(dict(engine=dict(info, gen=2 if state == "changed" else 1,
                                        version="0.1.89", context=196608),
                            live=dict(state="generating" if state == "busy" else "idle",
                                      queued=int(state == "queued"))))
        else:
            (root / "violation").touch()
            self.reply({}, 404)

    def do_POST(self):
        if (self.path not in ("/v1/messages/count_tokens", "/v1/messages")
                or any(k in self.headers for k in ("Authorization", "X-Api-Key", "Cookie",
                                                   "X-Account-ID", "Proxy-Authorization"))
                or self.headers.get("anthropic-version") != "2023-06-01"):
            (root / "violation").touch()
            self.reply({}, 400)
            return
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["model"] == model
        assert "metadata" not in body
        state = (root / "mode").read_text()
        with (root / "calls").open("a") as log:
            log.write(self.path + "\n")
        if self.path.endswith("count_tokens"):
            assert header not in self.headers
            self.reply({"input_tokens": 196600 if state == "boundary" else 11})
            return
        assert self.headers.get_all(header) == ["2:" + "a" * 32 + ":1"]
        if state == "redirect":
            self.send_response(302)
            self.send_header("Location", "http://localhost/unload")
            self.end_headers()
            return
        if state == "error":
            self.reply({"error": "private-marker"}, 429)
            return
        if state == "timeout":
            time.sleep(15)
            return
        if not body.get("stream"):
            content = body["messages"][-1]["content"]
            if isinstance(content, str):
                content = [{"type": "text", "text": content}]
            self.reply(dict(type="message", model=model, content=content,
                            usage={"output_tokens": 4}))
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(b'event: ping\ndata: {"type":"ping"}\n\n')
        if state == "stall":
            time.sleep(40)
            return
        if state == "stream_error":
            self.wfile.write(b'event: error\ndata: {"type":"error","error":"private-marker"}\n\n')
            return
        if state == "truncated":
            return
        self.wfile.write((root / "events").read_bytes())


forward = sys.argv[sys.argv.index("-L") + 1]
assert forward.endswith(":127.0.0.1:18082")
os.umask(0o077)
with socketserver.ThreadingUnixStreamServer(forward.split(":")[0], Handler) as server:
    os.chmod(forward.split(":")[0], 0o600)
    server.daemon_threads = True
    server.serve_forever()
