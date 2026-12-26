"""Offline bridge for the candidate's real HTTP handler. No real SSH or engine."""
import os
from pathlib import Path
import socketserver
import sys
from unittest.mock import patch

root = Path(__file__).parent
assert "-F" in sys.argv and "/dev/null" in sys.argv
assert "-oStrictHostKeyChecking=yes" in sys.argv
assert "ANTHROPIC_AUTH_TOKEN" not in os.environ
if "-N" not in sys.argv:
    assert "model-lock" in sys.argv[-1]
    print("InvocationID=" + "a" * 32)
    print("MainPID=12\nExecMainStartTimestamp=now\nNRestarts=0")
    print("12 now\n13 now strata-host")
    sys.exit(0)

os.environ["HOME"] = str(root)
os.environ["TMPDIR"] = str(root)
sys.path.insert(0, (root / "source").read_text())
from serve import server
from serve.frontend import ChatTemplate
from serve.test_server import DyingEngine

mode = (root / "mode").read_text()
tool = ("</think>\n\n<tool_call>\n<function=read>\n<parameter=path>\n"
        "synthetic.txt\n</parameter>\n</function>\n</tool_call>")
tok = server.ByteTokenizer()
engine = DyingEngine(tok, [tool, "</think>\n\naccepted"], max_context=196608)
engine.die_after = None
engine.gen = 1
engine.info = {"version": "0.1.89", "context": 196608}
if mode == "slow":
    engine.delay = 0.05
if mode == "batch":
    from serve.test_parallel import FAKE_BATCH
    script = root / "fake_engine.py"
    script.write_text(FAKE_BATCH.replace("READY 4096", "READY 196608"))
    popen = server.subprocess.Popen
    with patch.object(server.subprocess, "Popen",
                      lambda cmd, **kw: popen([sys.executable, "-B", str(script), *cmd[1:]], **kw)):
        engine = server.StrataEngine("fixture", ["--batch", "3"])
    assert engine.batch == 3
    engine.info.update({"context": 196608, "version": "0.1.89"})
svc = server.Service(engine, tok, ChatTemplate(Path(server.__file__).with_name("chat_template.jinja")),
                     model_name="swift-qwen4-35b-a3b", fit_max_tokens=False)
svc.host_names = server.host_names_for("127.0.0.1")
svc.api_monitor = False

def forbidden(*args, **kwargs):
    (root / "violation").touch()
    raise AssertionError("unexpected lifecycle action")

svc.load = svc.ensure_loaded = engine.restart = forbidden
generate = engine.generate
def counted(*args, **kwargs):
    with (root / "writes").open("a") as log:
        log.write(str(engine.gen) + "\n")
    try:
        yield from generate(*args, **kwargs)
    finally:
        (root / "finished").touch()
engine.generate = counted

class Handler(server.make_handler(svc)):
    def do_POST(self):
        if (self.path not in ("/v1/messages", "/v1/messages/count_tokens")
                or any(k in self.headers for k in ("Authorization", "X-Api-Key", "Cookie",
                                                   "X-Account-ID", "Proxy-Authorization"))):
            forbidden()
        flags = self.headers.get_all(server.LOADED_ONLY_HEADER, [])
        if self.path == "/v1/messages":
            if flags != [f"2:{svc.loaded_only_instance}:{engine.gen}"]:
                forbidden()
            if mode == "new-service":
                svc.loaded_only_instance = "b" * 32
            if mode == "new-generation":
                engine.gen += 1
        elif flags:
            forbidden()
        with (root / "calls").open("a") as log:
            log.write(self.path + "\n")
        super().do_POST()

class Forward(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True
    def get_request(self):
        conn, _ = super().get_request()
        return conn, ("127.0.0.1", 0)

forward = sys.argv[sys.argv.index("-L") + 1]
assert forward.endswith(":127.0.0.1:18082")
os.umask(0o077)
with Forward(forward.split(":")[0], Handler) as httpd:
    os.chmod(forward.split(":")[0], 0o600)
    httpd.serve_forever()
