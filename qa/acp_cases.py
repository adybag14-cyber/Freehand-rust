"""Protocol observations obtained from a real freehand acp child process."""

import contextlib
import fcntl
import json
import queue
import subprocess
import threading


@contextlib.contextmanager
def peer(exe, cwd, env):
    p = subprocess.Popen(
        [exe, "acp"],
        cwd=cwd,
        env=env,
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    replies = queue.Queue()

    def read():
        for line in p.stdout:
            replies.put(json.loads(line))
        replies.put(None)

    reader = threading.Thread(target=read, daemon=True)
    reader.start()

    def exchange(rid, method, params, before=()):
        frames = [
            *before,
            {"jsonrpc": "2.0", "id": rid, "method": method, "params": params},
        ]
        for frame in frames:
            p.stdin.write(json.dumps(frame) + "\n")
        p.stdin.flush()
        notices = []
        while True:
            row = replies.get(timeout=12)
            if row is None:
                raise AssertionError(f"ACP exited during {method}")
            if "id" in row and row["id"] == rid:
                return row.get("error", row.get("result")), notices
            notices.append(row)

    try:
        yield exchange
    finally:
        p.stdin.close()
        try:
            p.wait(5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(5)
        p.stdout.close()
        reader.join(1)


def compare(results, exe, cwd, home, env):
    from fakes import FakeResponses, say

    params = {"protocolVersion": 1, "clientCapabilities": {}}
    with peer(exe, cwd, env) as ask:
        results["ACP / before initialize"] = ask(1, "session/new", {})[0]
        results["ACP / invalid capabilities"] = ask(
            2, "initialize", {"protocolVersion": 1, "clientCapabilities": 42}
        )[0]
    with peer(exe, cwd, env) as ask:
        ignored = {"jsonrpc": "2.0", "method": "initialize", "params": params}
        results["ACP / ignore notification"] = ask(
            3, "session/new", {}, before=[ignored]
        )[0]
    server = FakeResponses([[say("Resent once")]])
    try:
        cfg = json.loads((home / "config.json").read_text())
        (home / "config.json").write_text(
            json.dumps({**cfg, "provider": "openai-responses", "api_base": server.url})
        )
        with peer(exe, cwd, env) as ask:
            hello, _ = ask(1, "initialize", params)
            if "agentInfo" in hello:
                hello["agentInfo"]["version"] = "<VERSION>"
            results["ACP / negotiated capabilities"] = hello
            results["ACP / duplicate initialize"] = ask(2, "initialize", params)[0]
            results["ACP / invalid params"] = ask(3, "session/new", [])[0]
            results["ACP / unknown method"] = ask(4, "absent", {})[0]
            results["ACP / unknown session"] = ask(
                5, "session/cancel", {"sessionId": "unknown"}
            )[0]
            results["ACP / invalid directory"] = ask(
                6, "session/new", {"cwd": "relative", "mcpServers": []}
            )[0]
            old = set((home / "sessions").iterdir())
            bad, _ = ask(7, "session/new", {"cwd": str(cwd), "mcpServers": [{}]})
            results["ACP / invalid binding leaves no session"] = [
                bad.get("code"),
                len(set((home / "sessions").iterdir()) - old),
            ]
            res, _ = ask(8, "session/new", {"cwd": str(cwd), "mcpServers": []})
            sid = res["sessionId"]
            directory = home / "sessions" / sid
            results["ACP / invalid prompt"] = ask(
                9, "session/prompt", {"sessionId": sid, "prompt": []}
            )[0]
            prompt = {
                "sessionId": sid,
                "prompt": [{"type": "text", "text": "A saved message"}],
            }
            state = directory / ".state"
            state.mkdir(exist_ok=True)
            with (state / "session.lock").open("a+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                res, _ = ask(10, "session/prompt", prompt)
                results["ACP / busy session"] = [res, len(server.requests)]
            res, updates = ask(11, "session/prompt", prompt)
            results["ACP / prompt after unlock"] = [
                res,
                len(server.requests),
                [
                    u["params"]["update"]["content"]["text"]
                    for u in updates
                    if u.get("method") == "session/update"
                    and u["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
                ],
            ]
        # A journal written in the format of an original Freehand session, with
        # more entries than upstream's bounded outbound queue can hold at once.
        with peer(exe, cwd, env) as ask:
            ask(1, "initialize", params)
            sid = ask(2, "session/new", {"cwd": str(cwd), "mcpServers": []})[0][
                "sessionId"
            ]
        log = home / "sessions" / sid / "log"
        log.mkdir(exist_ok=True)
        with (log / "journal.jsonl").open("w") as f:
            for i in range(150):
                for kind in ["user", "assistant"]:
                    f.write(json.dumps({"kind": kind, "text": f"{kind} {i}"}) + "\n")
        with peer(exe, cwd, env) as ask:
            ask(1, "initialize", params)
            res, updates = ask(
                2, "session/load", {"sessionId": sid, "cwd": str(cwd), "mcpServers": []}
            )
            results["ACP / long historical replay"] = [
                res,
                [u["params"]["update"]["content"]["text"] for u in updates],
            ]
    finally:
        server.close()
