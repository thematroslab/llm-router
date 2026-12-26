"""Local-only TLS fixture. All identities and credentials are disposable."""
import json
import os
from pathlib import Path
import ssl
import subprocess
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread

os.umask(0o077)
os.chdir(sys.argv[1])
MODEL = "swift-qwen4-35b-a3b"
CAPABILITY = {
    "schema": 1, "runtime": "strata", "model": MODEL, "max_body_bytes": 2097152,
    "active_worker": {
        "model": MODEL, "max_context": 196608, "source_commit": "a" * 40,
        "bounded_reasoning_version": 1, "unit": "strata-qwen.service",
        "pid": 1234,
    },
    "anthropic_loaded_only": {
        "version": 2, "header": "X-Strata-Loaded-Only", "instance": "c" * 32,
        "generation": 1, "quarantined": False,
    },
}


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def issue(name, extensions, issuer=None):
    config = Path(name + ".conf")
    config.write_text("[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN=fixture.invalid\n"
                      "[ext]\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n"
                      + extensions)
    args = ["req", "-new", "-newkey", "rsa:3072", "-nodes", "-sha256",
            "-keyout", name + ".key", "-config", str(config)]
    if issuer is None:
        openssl(*args, "-x509", "-days", "825", "-extensions", "ext", "-out", name + ".crt")
    else:
        openssl(*args, "-out", name + ".csr")
        openssl("x509", "-req", "-in", name + ".csr", "-CA", issuer + ".crt",
                "-CAkey", issuer + ".key", "-CAcreateserial", "-days", "90",
                "-sha256", "-extfile", str(config), "-extensions", "ext", "-out", name + ".crt")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.server.calls.append(self.path)
        if self.headers.get("Authorization") != "Bearer " + "b" * 64:
            return self.respond(401, {"message": "sensitive upstream detail"})
        if self.path != "/models/capabilities?model=" + MODEL:
            return self.respond(404, {})
        self.respond(200, CAPABILITY)

    def do_POST(self):
        self.server.calls.append(self.path)
        if (self.headers.get("Authorization") != "Bearer " + "b" * 64
                or self.headers.get("anthropic-version") != "2023-06-01"):
            return self.respond(403, {})
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if body["model"] != MODEL:
            return self.respond(400, {})
        if self.path == "/v1/messages/count_tokens":
            if self.headers.get("X-Test-Queue-Seconds") or self.headers.get("X-Strata-Loaded-Only"):
                return self.respond(400, {})
            return self.respond(200, {"input_tokens": 7})
        if (self.path != "/v1/messages"
                or self.headers.get("X-Test-Queue-Seconds") != "300"
                or self.headers.get("X-Strata-Loaded-Only") != "2:" + "c" * 32 + ":1"):
            return self.respond(400, {})
        data = json.dumps({"type": "message", "model": MODEL, "content": []}).encode()
        self.send_response(200)
        self.send_header("X-Test-Queue-Ms", "0")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def serve(name):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(name + ".crt", name + ".key")
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        server.calls = []
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        thread.start()
        try:
            print(server.server_port, flush=True)
            sys.stdin.readline()
        finally:
            server.shutdown()
            thread.join()
        print(json.dumps(server.calls), flush=True)


if len(sys.argv) == 2:
    san = "subjectAltName=DNS:fixture.invalid,IP:127.0.0.1\n"
    ca = "basicConstraints=critical,CA:TRUE\n" + san
    leaf = ("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
            "extendedKeyUsage=serverAuth\n")
    issue("ca", ca)
    issue("other", ca)
    issue("gateway", leaf + san, "ca")
    issue("wrong-host", leaf + "subjectAltName=IP:127.0.0.2\n", "ca")
else:
    serve(sys.argv[2])
