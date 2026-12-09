"""Run the installed Microsoft and Rust CLIs in separate temporary homes with the same inputs.

The upstream checkout is used only for its actual test servers. No provider credentials
or real model services are used. Each comparison retains both observations on failure.
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

PIN = "114545c3dfeaaa4c89a002c44178c88658ffd7d1"
COMMAND = "printf 'parity-fixture' > proof.txt; cat proof.txt"


def exercise(exe, tmp, candidate):
    from fakes import FakeResponses, call, say

    home, cwd = tmp / "state", tmp / "project"
    home.mkdir(parents=True)
    cwd.mkdir()
    env = {
        "HOME": str(tmp),
        "FREEHAND_HOME": str(home),
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "SHELL": "/bin/bash",
        "TZ": "UTC",
        "TERM": "dumb",
        "NO_COLOR": "1",
        "LANG": "C.UTF-8",
        "NO_PROXY": "*",
        "COLUMNS": "120",
    }
    results = {}

    def run(*args, stdin=None):
        return subprocess.run(
            [exe, *args],
            input=stdin,
            stdin=subprocess.DEVNULL if stdin is None else None,
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
            timeout=35,
            check=False,
        )

    def clean(value):
        if isinstance(value, str):
            return value.replace(str(tmp), "<ROOT>")
        return value

    def record(name, *args, stdin=None):
        r = run(*args, stdin=stdin)
        results[name] = [r.returncode, clean(r.stdout), clean(r.stderr)]
        return r

    record("status / empty credentials", "status")
    record("sessions / empty", "sessions")
    record("skills / untrusted project", "skills")
    record("headless / empty stdin", "-p", "-", stdin="  \n")
    record("sessions / missing export", "sessions", "export", "does-not-exist")
    record("sessions / missing remove", "sessions", "rm", "does-not-exist", "-y")
    record("trace / no session", "trace", "--verify")
    record("mcp / empty", "mcp")
    record("mcp / missing removal", "mcp", "remove", "missing")
    record("mcp / missing tool server", "mcp", "tools", "missing")
    record("gc / empty preview", "gc", "--dry-run")
    record("stats / empty", "stats")
    for name in ["auth.json", "web.json"]:
        (home / name).write_text("{}")
        (home / name).chmod(0o600)
    for key in ["missing", "configured", "insecure"]:
        if key == "configured":
            env["OPENAI_API_KEY"] = "local-fixture"
        if key == "insecure":
            (home / "auth.json").chmod(0o644)
        r = run("doctor")
        fields = {
            m[2]: m[1]
            for m in re.finditer(r"^\s*([✓✗!])\s+(\S+)", r.stdout, re.MULTILINE)
        }
        results["doctor / " + key] = [r.returncode, fields]
    (home / "auth.json").chmod(0o600)
    env["HTTPS_PROXY"] = "http://fixture:fixture@proxy.example:8080"
    r = run("doctor")
    results["doctor / proxy display"] = next(
        (
            line.strip()
            for line in r.stdout.splitlines()
            if re.search(r"✓\s+proxy\s+", line)
        ),
        None,
    )
    del env["HTTPS_PROXY"]
    record("status / environment key", "status")

    (home / "skills/example").mkdir(parents=True)
    (home / "skills/example/SKILL.md").write_text(
        "---\nname: example\ndescription: An example skill\n---\n"
    )
    record("skills / discovery", "skills")
    (home / "commands").mkdir()
    (home / "commands/hello.md").write_text(
        "---\ndescription: example\n---\nSay hello to $ARGUMENTS"
    )
    (home / "AGENTS.md").write_text("Personal fixture guidance.")
    (cwd / "AGENTS.md").write_text("Project fixture guidance.")
    cfg = {
        "provider": "openai-responses",
        "api_key_env": "OPENAI_API_KEY",
        "model": "fixture",
        "max_turns": 4,
        "request_max_retries": 0,
        "stream_max_retries": 0,
        "session_titles": "off",
        "unbounded_connection_retries": False,
        "projects": {str(cwd): "trusted"},
    }

    def clean_context(text):
        return clean(text)

    def scenario(
        name,
        script,
        args,
        *,
        streaming=True,
        limit=4,
        resume=False,
        protocol="openai-responses",
        backend=None,
        allowed=COMMAND,
        model="fixture",
    ):
        from fake_providers import FakeAnthropic, FakeChat

        factory = (
            backend
            or {
                "openai-responses": FakeResponses,
                "openai-chat": FakeChat,
                "anthropic": FakeAnthropic,
            }[protocol]
        )
        server = factory(script)
        try:
            (home / "config.json").write_text(
                json.dumps(
                    {
                        **cfg,
                        "provider": protocol,
                        "model": model,
                        "api_base": server.url,
                        "stream": streaming,
                        "max_turns": limit,
                    }
                )
            )
            flags = ["--allow-command", allowed] if candidate else []
            r = run(*flags, "-p", args, "--json")
            rows = [
                json.loads(line)
                for line in r.stdout.splitlines()
                if line.startswith("{")
            ]
            start = next((row for row in rows if row["type"] == "session"), {})
            result = next(
                (row for row in reversed(rows) if row["type"] == "result"), {}
            )
            path = Path(start["path"]) if start else None

            def events(rs):
                out = []
                for row in rs:
                    row = dict(row)
                    if row["type"] == "session":
                        row.update(id="<SID>", path="<SESSION>", version="<VERSION>")
                    if (
                        row["type"] == "result"
                        and path
                        and row.get("session") == str(path)
                    ):
                        row["session"] = "<SESSION>"
                    if row["type"] == "tool_end":
                        row["result"] = re.sub(
                            r"(\[exit -?\d+, )[\d.]+s\]", r"\1<TIME>s]", row["result"]
                        )
                    out.append(row)
                return out

            results[name + " / outcome"] = [
                r.returncode,
                result.get("status"),
                result.get("summary"),
            ]
            results[name + " / events"] = events(rows)
            if path and resume:
                other = os.environ["PARITY_OTHER_BIN"]
                r2 = subprocess.run(
                    [other, "trace", path.name, "--verify"],
                    cwd=cwd,
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=False,
                )
                results[name + " / trace readable by other CLI"] = [
                    r2.returncode,
                    "1 of 1 requests rebuild exactly as sent" in r2.stdout,
                ]
            if start:
                results[name + " / headless snapshot side effects"] = (
                    Path(start["path"]) / "snapshots.json"
                ).exists()
            results[name + " / call count"] = len(server.requests)

            def normalize_wire(raw):
                encoded = clean(json.dumps(raw))
                if path:
                    encoded = encoded.replace(clean(str(path)), "<SESSION>")
                encoded = re.sub(r"(\[exit -?\d+, )[\d.]+s\]", r"\1<TIME>s]", encoded)
                out = json.loads(encoded)
                if "prompt_cache_key" in out:
                    out["prompt_cache_key"] = "<SESSION_KEY>"
                return out

            results[name + " / subsequent requests"] = [
                normalize_wire(row) for row in server.requests[1:]
            ]
            if server.requests:
                body = server.requests[0]
                if protocol == "openai-responses":
                    results[name + " / first user input"] = clean_context(
                        body["input"][0]["content"][0]["text"]
                    )
                results[name + " / first request"] = normalize_wire(body)
            if resume and path:
                again = run("--resume", path.name, "-p", "Continue", "--json")
                results[name + " / resumed request"] = normalize_wire(
                    server.requests[-1]
                )
                results[name + " / resumed events"] = events(
                    [json.loads(line) for line in again.stdout.splitlines()]
                )
                md = run("sessions", "export", path.name)
                results[name + " / markdown"] = re.sub(
                    r"started [^\n]*",
                    "started <DATE>",
                    clean(md.stdout).replace(path.name, "<SID>"),
                )
                record(name + " / trace integrity", "trace", path.name, "--verify")
                extracted = run("trace", path.name, "--request", "2")
                results[name + " / trace request"] = (
                    normalize_wire(json.loads(extracted.stdout))
                    if extracted.returncode == 0
                    else extracted.returncode
                )
                lookup = run("sessions")
                results[name + " / list contains prompt title"] = args in lookup.stdout
                exp = run("sessions", "export", path.name, "--html")
                results[name + " / html"] = [
                    exp.returncode,
                    "<html" in exp.stdout.lower(),
                    "Hello from the oracle" in exp.stdout,
                    "Continue" in exp.stdout,
                    "Project fixture guidance." in exp.stdout,
                ]
            if (cwd / "proof.txt").exists():
                results[name + " / file"] = (cwd / "proof.txt").read_text()
                (cwd / "proof.txt").unlink()
        finally:
            server.close()

    scenario(
        "streamed reply",
        [[say("Hello from the oracle")], [say("Resumed answer")]],
        "First user prompt",
        resume=True,
    )
    scenario(
        "global stream setting and slash expansion",
        [[say("Hello JSON")]],
        "/hello Ada",
        streaming=False,
    )
    scenario(
        "streamed approved tool",
        [
            [call("bash", 1, command=COMMAND, description="Read fixture")],
            [say("Finished")],
        ],
        "Use the fixture",
    )
    scenario(
        "global turn setting",
        [[call("bash", 1, command=COMMAND, description="Read fixture")]],
        "One step",
        limit=1,
    )
    from fake_providers import text, thinking, tool_use

    scenario(
        "Chat Completions tool",
        [
            {
                "tool_calls": [
                    ("bash", {"command": COMMAND, "description": "Read fixture"})
                ]
            },
            {"content": "Finished"},
        ],
        "Read fixture",
        protocol="openai-chat",
    )
    scenario(
        "Chat Completions JSON",
        [("json", {"content": "Reply"})],
        "Plain answer",
        protocol="openai-chat",
    )
    scenario(
        "Anthropic tool",
        [
            [
                thinking("Considering input", "signed-fixture"),
                tool_use("bash", 1, command=COMMAND, description="Read fixture"),
            ],
            [text("Finished")],
        ],
        "Read fixture",
        protocol="anthropic",
    )
    edit = """printf '%s' '{"items":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Keep this fact"}]}]}' > "$FREEHAND_SESSION/transcript.json" """
    scenario(
        "model-edited context",
        [
            [call("bash", 1, command=edit, description="Edit fixture context")],
            [say("Kept the fact")],
        ],
        "Edit the test transcript",
        allowed=edit,
    )
    scenario(
        "interleaved Chat reasoning",
        [
            {
                "reasoning": "plan",
                "reasoning_details": [
                    {"type": "reasoning.text", "text": "plan", "index": 0}
                ],
                "tool_calls": [
                    (
                        "bash",
                        {"command": COMMAND, "description": "Read fixture"},
                        {
                            "extra_content": {
                                "google": {"thought_signature": "fixture-signature"}
                            }
                        },
                    )
                ],
            },
            {"content": "Done"},
        ],
        "Inspect the fixture",
        protocol="openai-chat",
        model="deepseek-v4-pro",
    )
    scenario(
        "Claude thinking and system notes",
        [
            [
                thinking("Plan", "signed-data"),
                tool_use("bash", 2, command=COMMAND, description="Read fixture"),
            ],
            [text("Done")],
        ],
        "Inspect the fixture",
        protocol="anthropic",
        model="claude-opus-5-5",
    )
    from fake_providers import _Server
    from fakes import send_json, send_sse, stream_events

    def custom(script):
        def respond(handler, index, body):
            case = script[min(index, len(script) - 1)]
            msg = {
                "status": "completed",
                "id": "response",
                "output": [say("Plain response")],
                "usage": {"input_tokens": 10, "output_tokens": 2},
            }
            if case == "no mime":
                send_sse(handler, stream_events(msg), content_type="")
            elif case == "json":
                send_json(handler, 200, msg)
            elif case == "refusal":
                msg["output"] = [
                    call("bash", 1, command=COMMAND, description="Read fixture"),
                    {
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "refusal", "refusal": "Declined"}],
                    },
                ]
                send_sse(handler, stream_events(msg))

        return _Server(respond)

    scenario(
        "Responses without content type",
        ["no mime"],
        "Read streaming answer",
        backend=custom,
    )
    scenario("Responses JSON transport", ["json"], "Read JSON answer", backend=custom)
    scenario("Provider refusal", ["refusal"], "Read fixture", backend=custom)
    # Exercise max_turns in its real scope: an existing session config.
    limit_server = FakeResponses(
        [[say("Ready")], [call("bash", 1, command=COMMAND, description="Read fixture")]]
    )
    try:
        (home / "config.json").write_text(
            json.dumps({**cfg, "api_base": limit_server.url})
        )
        seed = run("-p", "Prepare budget test", "--json")
        path = Path(json.loads(seed.stdout.splitlines()[0])["path"])
        config_path = path / "config.json"
        options = json.loads(config_path.read_bytes())
        options["max_turns"] = 1
        config_path.write_text(json.dumps(options))
        res = run(
            *(["--allow-command", COMMAND] if candidate else []),
            "--resume",
            path.name,
            "-p",
            "Run one step",
            "--json",
        )
        result = json.loads(res.stdout.splitlines()[-1])
        results["per-session turn budget"] = [
            res.returncode,
            result["status"],
            result["summary"],
            len(limit_server.requests),
        ]
    finally:
        limit_server.close()
    check_server = FakeResponses(
        [
            [
                call(
                    "bash",
                    1,
                    command="echo freehand-check && cat check_token.txt",
                    description="Read token",
                )
            ],
            [say("Completed check")],
        ]
    )
    try:
        (home / "config.json").write_text(
            json.dumps({**cfg, "api_base": check_server.url})
        )
        checked = run("check", "--effort", "low")
        reqs = check_server.requests
        results["check / model and shell round trip"] = [
            checked.returncode,
            len(reqs),
            len(reqs) > 1
            and any(
                "freehand-check" in str(v.get("output", ""))
                and "ok" in str(v.get("output", ""))
                for v in reqs[1]["input"]
                if v.get("type") == "function_call_output"
            ),
        ]
    finally:
        check_server.close()
    boundary = FakeResponses(
        [
            [call("bash", 1, command="printf comparison", description="Print fixture")],
            [say("Finished")],
        ]
    )
    try:
        (home / "config.json").write_text(json.dumps({**cfg, "api_base": boundary.url}))
        proc = run("-p", "Print the local fixture", "--json")
        events = [json.loads(l) for l in proc.stdout.splitlines()]
        results["shell authorization without an approved command"] = [
            e["result"].startswith("comparison\n[exit 0,")
            for e in events
            if e["type"] == "tool_end"
        ]
    finally:
        boundary.close()
    import login_cases

    login_cases.exercise(results, exe, tmp, env)
    import commands

    commands.exercise(results, run, record, env, home, cwd)
    commands.updater(results, exe, candidate, tmp, env, cwd)
    import acp_cases

    acp_cases.compare(results, exe, cwd, home, env)
    import terminal_cases

    terminal_cases.exercise(results, exe, tmp, env, candidate)
    try:
        terminal_cases.conflicts(results, exe, tmp, env, candidate)
    except AssertionError as exc:
        if not candidate:
            raise
        for case in [
            "refuse conflict",
            "explicit overwrite",
            "recover overwritten changes",
        ]:
            results.setdefault(
                "rewind / " + case, {"failed": str(exc).split("; tail=")[0]}
            )
    try:
        terminal_cases.shared_session(results, exe, tmp, env, candidate)
    except AssertionError as exc:
        if not candidate:
            raise
        for case in ("external continuation", "synchronized model history"):
            results.setdefault(
                "idle terminal / " + case, {"failed": str(exc).split("; tail=")[0]}
            )
    return results


def main():
    parser = argparse.ArgumentParser(__doc__)
    parser.add_argument("--reference", type=Path, required=True)
    parser.add_argument("--reference-tree", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--candidate-revision", default="local working tree")
    args = parser.parse_args()
    sha = subprocess.check_output(
        ["git", "-C", str(args.reference_tree), "rev-parse", "HEAD"], text=True
    ).strip()
    if sha != PIN:
        parser.error(f"expected upstream {PIN}, found {sha}")
    sys.path.insert(0, str((args.reference_tree / "tests").resolve()))
    with tempfile.TemporaryDirectory(prefix="freehand-oracle-") as d:
        os.environ["PARITY_OTHER_BIN"] = str(args.candidate.resolve())
        ref = exercise(str(args.reference.resolve()), Path(d) / "reference", False)
        os.environ["PARITY_OTHER_BIN"] = str(args.reference.resolve())
        rust = exercise(str(args.candidate.resolve()), Path(d) / "candidate", True)
        key = "streamed reply / trace readable by other CLI"
        ref_reads_rust = rust.pop(key)
        rust_reads_ref = ref.pop(key)
        for name, val in [
            ("Microsoft reads Rust trace", ref_reads_rust),
            ("Rust reads Microsoft trace", rust_reads_ref),
        ]:
            ref[name] = [0, True]
            rust[name] = val
        import terminal_cases

        env = {
            "PATH": "/usr/local/bin:/usr/bin:/bin",
            "SHELL": "/bin/bash",
            "LANG": "C.UTF-8",
            "OPENAI_API_KEY": "local-fixture",
            "NO_PROXY": "*",
            "HOME": d,
        }
        for reverse in [False, True]:
            name = "undo interoperability / " + (
                "Rust writes, Microsoft restores"
                if reverse
                else "Microsoft writes, Rust restores"
            )
            ref[name] = True
            first, second = (
                (args.candidate, args.reference)
                if reverse
                else (args.reference, args.candidate)
            )
            try:
                rust[name] = terminal_cases.interchange(
                    str(first.resolve()),
                    str(second.resolve()),
                    Path(d) / ("cross-" + str(reverse)),
                    env,
                    reverse,
                )
            except (AssertionError, KeyError, subprocess.TimeoutExpired) as exc:
                rust[name] = {"failed": str(exc).split("; tail=")[0]}
    cases = {
        k: {
            "pass": ref.get(k) == rust.get(k),
            "reference": ref.get(k),
            "candidate": rust.get(k),
        }
        for k in dict.fromkeys([*ref, *rust])
    }
    boundary = "shell authorization without an approved command"
    guard = cases[boundary]
    guard["intentional_difference"] = True
    guard_ok = guard["reference"] == [True] and guard["candidate"] == [False]
    failures = [name for name, c in cases.items() if name != boundary and not c["pass"]]
    if not guard_ok:
        failures.append(boundary)
    summary = {
        "observations": len(cases),
        "matched": sum(c["pass"] for c in cases.values()),
        "unexpected_differences": len(failures),
        "expected_differences": int(guard_ok),
    }
    args.report.write_text(
        json.dumps(
            {
                "reference": sha,
                "candidate_revision": args.candidate_revision,
                "candidate_sha256": hashlib.sha256(
                    args.candidate.read_bytes()
                ).hexdigest(),
                "summary": summary,
                "cases": cases,
            },
            indent=2,
            ensure_ascii=False,
        )
        + "\n",
        encoding="utf-8",
    )
    print(
        f"{summary['matched']}/{len(cases)} matched, {len(failures)} unexpected differences, {int(guard_ok)} verified authorization difference"
    )
    for name in failures:
        print("DIFF", name)
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
