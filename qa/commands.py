"""Credential, catalog, MCP, session management, and maintenance entry points."""

import contextlib
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread


@contextlib.contextmanager
def catalog():
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            response = (
                {
                    "models": [
                        {"slug": "z-first", "display_name": "First model"},
                        {"slug": "private", "visibility": "hidden"},
                        {"slug": "a-second"},
                    ]
                }
                if self.path.endswith("/models")
                else {
                    "local": {
                        "models": {
                            "example/demo": {
                                "name": "Friendly model",
                                "limit": {"context": 2048, "output": 128},
                                "cost": {"input": 2, "output": 3},
                                "reasoning": True,
                            }
                        }
                    }
                }
            )
            data = json.dumps(response).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = Thread(
        target=httpd.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True
    )
    thread.start()
    try:
        yield f"http://127.0.0.1:{httpd.server_port}"
    finally:
        httpd.shutdown()
        httpd.server_close()
        thread.join()


def exercise(results, run, record, env, home, cwd):
    env.pop("OPENAI_API_KEY", None)
    record(
        "login / custom key", "login", "--key-env", "FIXTURE_KEY", stdin="example-key\n"
    )
    auth = json.loads((home / "auth.json").read_bytes())
    results["login / stored key and mode"] = [
        auth["api_keys"].get("FIXTURE_KEY") == "example-key",
        (home / "auth.json").stat().st_mode & 0o777,
    ]
    record("status / saved custom key", "status")
    record("logout / saved custom key", "logout", "--key-env", "FIXTURE_KEY")
    record("logout / missing custom key", "logout", "--key-env", "FIXTURE_KEY")
    record("login / empty key", "login", "openai", stdin="\n")
    env["OPENAI_API_KEY"] = "local-fixture"
    script = cwd / "mcp.py"
    script.write_text("""import json,sys
for line in sys.stdin:
    q=json.loads(line)
    if 'id' not in q: continue
    method=q['method']
    if method=='initialize':result={'protocolVersion':'2025-06-18','capabilities':{'tools':{}}}
    elif method=='tools/list':result={'tools':[{'name':'echo','description':'Echo a value\\nSecond line','inputSchema':{'type':'object'}}]}
    else:
        arg=q['params']['arguments']
        result={'content':[{'type':'text','text':'first'},{'type':'text','text':arg.get('value','last')}],'isError':arg.get('error',False)}
    print(json.dumps({'jsonrpc':'2.0','id':q['id'],'result':result}),flush=True)
""")
    record("mcp / add", "mcp", "add", "fixture", "--", sys.executable, str(script))
    record("mcp / configured list", "mcp", "list")
    record("mcp / list tools", "mcp", "tools", "fixture")
    record("mcp / describe tool", "mcp", "tools", "fixture", "echo")
    r = run("mcp", "tools", "fixture", "--json")
    results["mcp / schema"] = [
        r.returncode,
        json.loads(r.stdout) if r.returncode == 0 else None,
    ]
    record(
        "mcp / stdin arguments",
        "mcp",
        "call",
        "fixture",
        "echo",
        "-",
        stdin='{"value":"from stdin"}',
    )
    record(
        "mcp / server tool error", "mcp", "call", "fixture", "echo", '{"error":true}'
    )
    record("mcp / remove", "mcp", "remove", "fixture")
    with catalog() as url:
        (home / "config.json").write_text(
            json.dumps(
                {"provider": "openai-responses", "api_base": url, "model": "fixture"}
            )
        )
        record("models / names visibility and order", "models")
        r = run("models", "--sync", "--catalog-url", url + "/catalog")
        results["models / catalog sync"] = [
            r.returncode,
            r.stdout.replace(str(home), "<STATE>"),
        ]
        cache = json.loads((home / "models.json").read_bytes())["models"]
        results["models / catalog metadata"] = {
            k: {
                field: v.get(field)
                for field in [
                    "context_window",
                    "max_output_tokens",
                    "pricing",
                    "display_name",
                ]
            }
            for k, v in cache.items()
            if k in ("demo", "example/demo")
        }
    trace = home / "trace" / "unused"
    trace.mkdir(parents=True, exist_ok=True)
    (trace / "data").write_text("123")
    trash = home / "trash" / "expired"
    trash.mkdir(parents=True)
    (trash / ".trashed-at").write_text("")
    os.utime(trash / ".trashed-at", (time.time() - 86400 * 60,) * 2)
    for preview in (True, False):
        r = run("gc", *(["--dry-run"] if preview else []))
        results["gc / " + ("preview targets" if preview else "expire targets")] = [
            r.returncode,
            trace.exists(),
            trash.exists(),
            r.stdout,
            r.stderr,
        ]
    r = run("sessions", "--all")
    ids = [
        row.split()[0]
        for row in r.stdout.splitlines()
        if row.strip() and (home / "sessions" / row.split()[0]).is_dir()
    ]
    if ids:
        sid = ids[0]
        r = run("sessions", "rm", sid, "--yes")
        results["sessions / permanent removal"] = [
            r.returncode,
            (home / "sessions" / sid).exists(),
            (home / "trace" / sid).exists(),
            r.stdout.replace(sid, "<SID>"),
        ]


def updater(results, exe, candidate, tmp, env, cwd):
    import importlib.util
    import shutil
    import subprocess
    from pathlib import Path

    root = tmp / "disposable-install"
    bindir = root / "bin"
    bindir.mkdir(parents=True)
    shimdir = tmp / "test-package-managers"
    shimdir.mkdir()
    marker = tmp / "manager-argv"
    if candidate:
        installed = bindir / "freehand"
        shutil.copy2(exe, installed)
        (root / ".crates.toml").write_text("")
        command = [str(installed), "update"]
        manager = "cargo"
    else:
        # Load the exact installed Microsoft package under a disposable prefix.
        subprocess.run(
            [sys.executable, "-m", "venv", "--without-pip", str(root)], check=True
        )
        (root / "uv-receipt.toml").write_text("")
        install = Path(importlib.util.find_spec("freehand").origin).parents[1]
        env = {**env, "PYTHONPATH": str(install)}
        command = [str(bindir / "python"), "-m", "freehand", "update"]
        manager = "uv"
    shim = shimdir / manager
    shim.write_text(
        '#!/bin/sh\nprintf \'%s\\n\' "$@" > "$PARITY_MARK"\nexit "$PARITY_RC"\n'
    )
    shim.chmod(0o755)
    for rc in (0, 7):
        marker.unlink(missing_ok=True)
        ran = subprocess.run(
            command,
            cwd=cwd,
            env={
                **env,
                "PATH": str(shimdir) + ":" + env["PATH"],
                "PARITY_MARK": str(marker),
                "PARITY_RC": str(rc),
                "PIP_NO_INDEX": "1",
                "CARGO_NET_OFFLINE": "true",
            },
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
        argv = marker.read_text().splitlines() if marker.exists() else []
        supplied = (
            argv[:3] == ["install", "--locked", "--git"]
            if candidate
            else argv == ["tool", "upgrade", "freehand-ai"]
        )
        results[f"update / manager exit {rc}"] = [ran.returncode, supplied]
