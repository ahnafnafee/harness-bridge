"""Offline OpenCode 2.4.5 native creation, migration, resume and append test.

python scripts/verify_opencode_resume.py --bridge target/debug/harness-bridge --opencode opencode

On Windows use the actual .exe paths. The only configured provider is a
loopback chat-completions stub. Both homes and the project are disposable.
"""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Stub(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(request["messages"])
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        reply = self.server.reply
        for delta, finish in [({"role": "assistant", "content": reply}, None), ({}, "stop")]:
            chunk = {
                "id": "cmpl-1", "model": "stub", "created": 1700000000,
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
        self.wfile.write(b"data: [DONE]\n\n")


def check(directory, bridge, opencode, server):
    env = {k: v for k, v in os.environ.items() if k.upper() in {
        "SYSTEMROOT", "WINDIR", "PATH", "COMSPEC", "TEMP", "TMP", "PATHEXT", "USERNAME",
    }}
    for key in ("USERPROFILE", "HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME",
                "XDG_CACHE_HOME", "XDG_STATE_HOME", "APPDATA", "LOCALAPPDATA"):
        env[key] = str(directory)
    env.update(OPENCODE_DISABLE_AUTOUPDATE="1", OPENCODE_DISABLE_MODELS_FETCH="1",
               OPENCODE_DISABLE_DEFAULT_PLUGINS="1", OPENCODE_DISABLE_CLAUDE_CODE="1")
    project = directory / "project"
    project.mkdir()
    config = {
        "enabled_providers": ["stub"], "model": "stub/stub", "small_model": "stub/stub",
        "provider": {"stub": {
            "npm": "@ai-sdk/openai-compatible", "name": "stub",
            "options": {"apiKey": "stub", "baseURL": f"http://127.0.0.1:{server.server_port}/v1"},
            "models": {"stub": {"name": "stub"}},
        }},
    }
    (project / "opencode.json").write_text(json.dumps(config), encoding="utf-8")

    def run(*args):
        return subprocess.check_output(args, env=env, cwd=project, timeout=90, encoding="utf-8")

    def hb(*args):
        return json.loads(run(bridge, "--json", "--opencode-home", directory / "opencode",
                              "--claude-home", directory / "claude", *args))

    version = run(opencode, "--version").strip()
    if version not in ("opencode v2.4.5", "2.4.5"):
        raise RuntimeError(f"Expected OpenCode 2.4.5, found {version}")
    server.requests = []
    server.reply = "first-reply-431"
    native = (opencode, "run", "--standalone", "--model", "stub/stub")
    run(*native, "--title", "native-source", "first-request-219")
    if not server.requests:
        raise RuntimeError("No native request received")
    imported = hb("migrate", "native-source", "--from", "opencode", "--to", "claude")
    restored = hb("migrate", imported["native_id"], "--from", "claude", "--to", "opencode")
    session = restored["native_id"]
    server.requests.clear()
    server.reply = "second-reply-853"
    run(*native, "--session", session, "second-request-607")
    expected = [("user", "first-request-219"), ("assistant", "first-reply-431"),
                ("user", "second-request-607")]
    for request in server.requests:
        content = [(m["role"], marker) for m in request for _, marker in expected
                   if marker in json.dumps(m.get("content"))]
        if content == expected:
            break
    else:
        raise RuntimeError("Resumed model did not receive the expected ordered conversation")
    archive = directory / "continued.hbridge.json"
    hb("export", session, "--from", "opencode", "--output", archive)
    text = archive.read_text(encoding="utf-8")
    if not all(marker in text for _, marker in expected) or server.reply not in text:
        raise RuntimeError("The continued session did not retain both turns")
    print("OpenCode 2.4.5 -> Claude transcript -> OpenCode: native request and append passed")


def executable(name):
    path = shutil.which(name)
    if not path:
        raise FileNotFoundError(name)
    return str(Path(path).resolve())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bridge", default="harness-bridge")
    parser.add_argument("--opencode", default="opencode")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as root, ThreadingHTTPServer(("127.0.0.1", 0), Stub) as stub:
        threading.Thread(target=stub.serve_forever, daemon=True).start()
        try:
            check(Path(root), executable(args.bridge), executable(args.opencode), stub)
        finally:
            stub.shutdown()
