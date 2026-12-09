"""Only temporary accounts on the upstream project's loopback identity fixture are used here."""

import base64
import hashlib
import json
import queue
import subprocess
import threading
import urllib.parse
import urllib.request


def exercise(results, exe, root, env):
    from fakes import FakeAuth
    from freehand import cli, session

    for service, (_, provider, key) in cli.KEY_SERVICES.items():
        home = root / ("login-" + service)
        home.mkdir()
        local = {**env, "FREEHAND_HOME": str(home)}
        local.pop("OPENAI_API_KEY", None)
        args = [exe, "login", service, "--default"]
        if service.startswith("azure"):
            args += ["--resource", "parity-example", "--deployment", "fixture"]
        if service.startswith("bedrock"):
            args += ["--region", "eu-west-2"]
        r = subprocess.run(
            args,
            env=local,
            cwd=root,
            input="test-only\n",
            capture_output=True,
            text=True,
            timeout=8,
            check=False,
        )
        cfg = (
            json.loads((home / "config.json").read_bytes())
            if (home / "config.json").is_file()
            else {}
        )
        auth = (
            json.loads((home / "auth.json").read_bytes())
            if (home / "auth.json").is_file()
            else {}
        )
        results["login preset / " + service] = [
            r.returncode,
            cfg.get("provider", "openai-responses"),
            cfg.get(
                "api_base",
                {
                    "openai-responses": "https://api.openai.com/v1",
                    "anthropic": "https://api.anthropic.com",
                }.get(provider),
            ),
            cfg.get("model", session.DEFAULT_MODELS.get(provider)),
            auth.get("api_keys", {}).get(key) == "test-only",
            "test-only" in json.dumps(cfg)
            or "test-only" in r.stdout
            or "test-only" in r.stderr,
        ]
    for granted in [True, False]:
        server = (
            FakeAuth() if granted else FakeAuth(scope="openid email offline_access")
        )
        home = root / ("oauth-" + str(granted))
        home.mkdir()
        local = {
            **env,
            "FREEHAND_HOME": str(home),
            "FREEHAND_AUTH_BASE": server.url,
            "PYTHONUNBUFFERED": "1",
        }
        p = subprocess.Popen(
            [exe, "login", "--no-browser", "--port", "0"],
            env=local,
            cwd=root,
            text=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        incoming = queue.Queue()

        def pump(p=p, incoming=incoming):
            for line in p.stdout:
                incoming.put(line.strip())
            incoming.put(None)

        thread = threading.Thread(target=pump, daemon=True)
        thread.start()
        name = "OAuth / " + ("plan granted" if granted else "plan withheld")
        try:
            while True:
                line = incoming.get(timeout=8)
                if line is None:
                    raise AssertionError("no authorization URL")
                if line.startswith(("https://", "http://")):
                    break
            if not line.startswith(server.url + "/"):
                results[name] = "local test issuer unsupported"
                continue
            params = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(line).query))
            server.nonce = params["nonce"]
            cb = urllib.parse.urlsplit(params["redirect_uri"])
            assert cb.hostname == "127.0.0.1" and cb.path == "/auth/callback"
            callback = (
                params["redirect_uri"]
                + "?"
                + urllib.parse.urlencode(
                    {
                        "code": "fixture",
                        "state": params["state"],
                        "client_id": server.client_id,
                    }
                )
            )
            urllib.request.urlopen(callback, timeout=4).read()
            rc = p.wait(timeout=8)
            if not (home / "auth.json").is_file():
                results[name] = ["no account saved", rc]
                continue
            data = json.loads((home / "auth.json").read_bytes())
            account = data["accounts"][data["active"]]
            form = server.forms[-1]
            pkce = (
                base64.urlsafe_b64encode(
                    hashlib.sha256(form["code_verifier"].encode()).digest()
                )
                .decode()
                .rstrip("=")
            )
            results[name] = [
                rc,
                account["plan_usage"],
                account["client_id"],
                account["issuer"] == server.url,
                pkce == params["code_challenge"],
                form["redirect_uri"] == params["redirect_uri"],
                (home / "auth.json").stat().st_mode & 0o777,
            ]
            r = subprocess.run(
                [exe, "logout"],
                env=local,
                cwd=root,
                capture_output=True,
                text=True,
                timeout=8,
                check=False,
            )
            account = json.loads((home / "auth.json").read_bytes())["accounts"][
                data["active"]
            ]
            results[name + " / revoke"] = [
                r.returncode,
                len(server.revoked),
                "refresh_token" in account,
                account["client_id"],
            ]
        finally:
            if p.poll() is None:
                p.terminate()
            p.wait(timeout=4)
            p.stdout.close()
            thread.join(1)
            server.close()
