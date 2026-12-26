"""Opt-in macOS check with the real isolated CLI and a scripted Strata engine.

Run from the checkout with the staged synthetic worker's Python dependencies.
Only the disposable project is trusted. Do not use an existing project or key.
"""
import argparse
import asyncio
import importlib.util
import json
import os
from pathlib import Path
import ssl
import subprocess
import tempfile
from unittest.mock import patch

from aiohttp import ClientSession, web
from serve import frontend, server
from serve.frontend import ChatTemplate
from serve.test_server import DyingEngine


def tool(name, args):
    params = "".join(f"<parameter={key}>\n{value}\n</parameter>\n" for key, value in args.items())
    return f"</think>\n\n<tool_call>\n<function={name}>\n{params}</function>\n</tool_call>"


def test_binary():
    result = subprocess.run(
        ["cargo", "test", "--locked", "--workspace", "--no-run", "--message-format=json"],
        stdout=subprocess.PIPE, text=True, check=True,
    )
    binaries = [m["executable"] for m in map(json.loads, result.stdout.splitlines())
                if m.get("executable") and m["target"]["name"] == "llm-router" and m["profile"]["test"]]
    binary, = binaries
    return Path(binary).resolve()


def tls_context(root):
    config = root / "cert.conf"
    config.write_text(
        "[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ext\n"
        "[dn]\nCN=fixture.invalid\n[ext]\nsubjectAltName=IP:127.0.0.1\n"
        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\n"
    )
    cert = root / "gateway.crt"
    key = root / "server.pem"
    subprocess.run(
        ["openssl", "req", "-x509", "-nodes", "-newkey", "rsa:3072", "-days", "1",
         "-keyout", key, "-out", cert, "-config", config], check=True, capture_output=True,
    )
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    return tls


async def exercise(gateway_path, template_path, binary, root):
    spec = importlib.util.spec_from_file_location("gateway", gateway_path)
    g = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(g)
    scratch = root / "project"
    scratch.mkdir(mode=0o700)
    code = "def add(a, b):\n    return a - b\n"
    test = ("from arithmetic import add\nassert add(40, 2) == 42\n"
            "assert add(-4, 3) == -1\nassert add(0, 0) == 0\nprint('CHECK_OK')\n")
    (scratch / "arithmetic.py").write_text(code)
    (scratch / "test_arithmetic.py").write_text(test)
    check = ["/usr/bin/python3", "-B", "test_arithmetic.py"]
    before = subprocess.run(check, cwd=scratch, capture_output=True)
    assert before.returncode == 1 and b"AssertionError" in before.stderr
    tls = tls_context(root)
    key = "a" * 64
    (root / "gateway.key").write_text(key)
    frontend.use_family("qwen4")
    template = ChatTemplate(template_path)
    assert template._is_qwen4
    script = [
        "</think>OK",
        tool("Read", {"file_path": str(scratch / "arithmetic.py")}),
        tool("Edit", {"file_path": str(scratch / "arithmetic.py"),
                      "old_string": "return a - b", "new_string": "return a + b"}),
        tool("Bash", {"command": "/usr/bin/python3 -B test_arithmetic.py",
                      "description": "Run the synthetic arithmetic checks"}),
        "</think>CHECK_OK", "</think>42",
    ]
    tokenizer = server.ByteTokenizer()
    engine = DyingEngine(tokenizer, script, max_context=196608)
    engine.die_after = None
    engine.gen = 1
    engine.delay = 0.004
    engine.info = {"version": "0.1.89", "context": 196608}
    svc = server.Service(engine, tokenizer, template, model_name=g.QWEN, fit_max_tokens=False)
    svc.set_family("qwen4")
    svc.config_effort = "high"
    worker = server.serve(svc, host="127.0.0.1", port=0)
    g.WORKER = f"http://127.0.0.1:{worker.server_address[1]}"
    g.MODEL_LOCK = root / "model-lock"
    g.MODEL_LOCK.write_text("qwen")
    config = {
        "strata_models": {g.QWEN: {"unit": "strata-qwen.service", "parallel": 1,
                                   "context_tokens": 196608, "max_output_tokens": 49152}},
        "strata_runtime_identity": {g.QWEN: {"source_path": str(root), "source_commit": "a" * 40,
                                            "bounded_reasoning_version": 1}},
    }
    try:
        async with ClientSession() as session:
            gateway = g.Gateway(config, session, ["fixture-ordinary"], key)

            async def command(*args):
                return "1234"

            gateway.backend.command = command
            seen = []
            counted = []

            async def route(req):
                if req.path in (g.COUNT, g.MESSAGES):
                    data = await req.json()
                    assert "metadata" not in data and "output_config" not in data
                    assert all(m["role"] in ("user", "assistant") for m in data["messages"])
                    assert data["model"] == g.QWEN and data["thinking"] == {"type": "adaptive"}
                    assert req.headers.get("Authorization") == "Bearer " + key
                    assert "X-Api-Key" not in req.headers
                    if req.path == g.COUNT:
                        assert "X-Strata-Loaded-Only" not in req.headers
                        counted.append(data)
                    else:
                        assert counted.pop(0) == data
                        assert data["stream"] is True and data["max_tokens"] == 32000
                        assert req.headers.get("X-Strata-Loaded-Only", "").startswith("2:")
                        blocks = [b for m in data["messages"] if isinstance(m["content"], list)
                                  for b in m["content"]]
                        calls = [b for b in blocks if b["type"] == "tool_use"]
                        results = [b for b in blocks if b["type"] == "tool_result"]
                        assert [r["tool_use_id"] for r in results] == [c["id"] for c in calls]
                        assert not any(r.get("is_error") for r in results)
                        if len(results) == 1:
                            assert "return a - b" in str(results[0]["content"])
                        if len(results) == 3:
                            assert "CHECK_OK" in str(results[-1]["content"])
                        seen.append(len(results))
                        print("Stream", len(seen), "matched tool results", len(results), flush=True)
                return await gateway.handle(req)

            api = web.Application(client_max_size=g.MAX_BODY_BYTES + 1)
            api.router.add_route("*", "/{path:.*}", route)
            runner = web.AppRunner(api, handler_cancellation=True, access_log=None)
            await runner.setup()
            try:
                await web.TCPSite(runner, "127.0.0.1", 0, ssl_context=tls).start()
                env = dict(
                    HOME=str(Path.home()), PATH="/usr/bin:/bin:/usr/sbin:/sbin",
                    LANG="en_US.UTF-8", TERM="xterm-256color", TMPDIR=str(root),
                    LLM_ROUTER_FIXTURE_PORT=str(runner.addresses[0][1]),
                    LLM_ROUTER_FIXTURE_DIR=str(root), LLM_ROUTER_SYNTHETIC_PROJECT=str(scratch),
                )
                with patch.object(g, "Path") as proc:
                    proc.return_value.resolve.return_value = root
                    child = await asyncio.create_subprocess_exec(
                        binary, "--exact", "tests::real_cli::real_cli", "--ignored", "--nocapture",
                        cwd=scratch, env=env,
                    )
                    status = await child.wait()
                assert status == 0 and engine.restarts == 0 and gateway.switch.active == 0
                assert not counted and seen == [0, 0, 1, 2, 3, 3]
                assert (scratch / "arithmetic.py").read_text() == code.replace("a - b", "a + b")
                assert (scratch / "test_arithmetic.py").read_text() == test
                assert subprocess.check_output(check, cwd=scratch) == b"CHECK_OK\n"
                print("PASS: six streams, three tool continuations, follow-up and independent test")
            finally:
                await runner.cleanup()
    finally:
        worker.shutdown()
        worker.server_close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("gateway", type=Path)
    parser.add_argument("template", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    binary = test_binary()
    with tempfile.TemporaryDirectory(prefix="cli-") as directory:
        asyncio.run(exercise(args.gateway.resolve(), args.template.resolve(), binary,
                             Path(directory).resolve()))
