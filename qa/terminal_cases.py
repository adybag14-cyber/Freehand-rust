"""Drive a real tty for both programs. Each process owns only a disposable test project."""

import contextlib
import fcntl
import json
import os
import select
import signal
import struct
import termios
import time


@contextlib.contextmanager
def terminal(argv, cwd, env, *, resizable=False):
    pid, fd = os.forkpty()
    if pid == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 140, 0, 0))
            os.chdir(cwd)
            os.execve(argv[0], argv, {**env, "TERM": "xterm-256color", "NO_COLOR": "1"})
        finally:
            os._exit(127)
    buf = bytearray()

    def wait(predicate, timeout=12):
        deadline = time.monotonic() + timeout
        while not predicate(bytes(buf)):
            if time.monotonic() > deadline:
                raise AssertionError(
                    "terminal timed out; tail=" + repr(bytes(buf[-600:]))
                )
            if not select.select([fd], [], [], 0.05)[0]:
                continue
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                chunk = b""
            if not chunk:
                raise AssertionError(
                    "unexpected terminal exit; tail=" + repr(bytes(buf[-600:]))
                )
            buf.extend(chunk)
            if b"\x1b[6n" in chunk:
                os.write(fd, b"\x1b[1;1R")
        return bytes(buf)

    try:

        def send(data):
            position = len(buf)
            os.write(fd, data)
            return position

        def resize(rows, cols):
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
            os.kill(pid, signal.SIGWINCH)

        yield (wait, send, resize) if resizable else (wait, send)
    finally:
        try:
            os.write(fd, b"/quit\r")
        except OSError:
            pass
        until = time.monotonic() + 2
        while time.monotonic() < until:
            if os.waitpid(pid, os.WNOHANG)[0]:
                break
            time.sleep(0.03)
        else:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
        os.close(fd)


def exercise(results, exe, root, env, candidate):
    from fakes import FakeResponses, call, say

    cwd = root / "tty-project"
    cwd.mkdir()
    home = root / "tty-state"
    home.mkdir()
    filename = cwd / "tracked.txt"
    filename.write_text("before")
    command = "printf after > tracked.txt"
    srv = FakeResponses(
        [
            [call("bash", 1, command=command, description="Edit fixture")],
            [say("Terminal turn complete")],
            [say("Second answer")],
        ]
    )
    (home / "config.json").write_text(
        json.dumps(
            {
                "provider": "openai-responses",
                "api_base": srv.url,
                "model": "fixture",
                "projects": {str(cwd): "trusted"},
                "session_titles": "off",
                "progress_updates": False,
                "theme": "dark",
            }
        )
    )
    try:
        args = (
            [exe]
            + (["--allow-command", command] if candidate else [])
            + ["Edit the fixture"]
        )
        with terminal(args, cwd, {**env, "FREEHAND_HOME": str(home)}) as (wait, send):
            wait(lambda b: b"Terminal turn complete" in b)

            # Wait for the turn-end checkpoint before issuing /undo.
            def committed(_):
                ds = list((home / "sessions").iterdir())
                if not ds:
                    return False
                index = ds[0] / "snapshots.json"
                if index.is_file():
                    return any(c.get("end") for c in json.loads(index.read_bytes()))
                return any(
                    json.loads(p.read_bytes()).get("after") is not None
                    for p in (ds[0] / "snapshots").glob("*.json")
                )

            wait(committed)
            sid = next((home / "sessions").iterdir())
            index = sid / "snapshots.json"
            results["terminal / durable checkpoint"] = index.exists() and bool(
                json.loads(index.read_bytes())[0].get("end")
            )
            results["terminal / model edit"] = filename.read_text()
            send(b"/undo\r")
            # Observe both implementations, including an immediate restore on an old binary.
            output = wait(
                lambda b: (
                    b"Undo these changes?" in b or filename.read_text() == "before"
                )
            )
            asks = b"Undo these changes?" in output
            results["terminal / asks before undo"] = asks
            if asks:
                send(b"\r")
                wait(lambda b: b"Kept." in b or b"Kept changes" in b)
                results["terminal / decline preserves file"] = filename.read_text()
                mark = send(b"/undo\r")
                wait(lambda b: b"Undo these changes?" in b[mark:])
                send(b"\x1b[B")
                time.sleep(0.1)
                send(b"\r")
            else:
                results["terminal / decline preserves file"] = filename.read_text()
            wait(lambda _: filename.read_text() == "before")
            results["terminal / confirmed restore"] = filename.read_text()
            send(b"Continue after undo\r")
            wait(lambda b: b"Second answer" in b)
            wire = json.dumps(srv.requests[-1]["input"])
            results["terminal / undo preserves conversation"] = (
                "Terminal turn complete" in wire
            )
            results["terminal / tells model about undo"] = (
                "tracked.txt" in wire and "[harness] the user" in wire
            )
    finally:
        srv.close()


def interchange(writer, reader, root, env, writer_is_rust):
    from fakes import FakeResponses, call, say

    root.mkdir()
    home = root / "state"
    cwd = root / "project"
    home.mkdir()
    cwd.mkdir()
    file = cwd / "tracked.txt"
    file.write_text("before")
    command = "printf after > tracked.txt"
    server = FakeResponses(
        [
            [call("bash", 1, command=command, description="Edit fixture")],
            [say("Interop checkpoint recorded")],
        ]
    )
    (home / "config.json").write_text(
        json.dumps(
            {
                "api_base": server.url,
                "provider": "openai-responses",
                "model": "fixture",
                "projects": {str(cwd): "trusted"},
                "session_titles": "off",
                "progress_updates": False,
                "theme": "dark",
            }
        )
    )
    local = {**env, "FREEHAND_HOME": str(home)}
    try:
        argv = (
            [writer]
            + (["--allow-command", command] if writer_is_rust else [])
            + ["Create checkpoint"]
        )
        with terminal(argv, cwd, local) as (wait, send):
            wait(lambda b: b"Interop checkpoint recorded" in b)

            def finished(_):
                ds = list((home / "sessions").iterdir())
                idx = ds[0] / "snapshots.json"
                if not idx.is_file():
                    return any(
                        json.loads(f.read_text()).get("after") is not None
                        for f in (ds[0] / "snapshots").glob("*.json")
                    )
                return any(e.get("end") for e in json.loads(idx.read_bytes()))

            wait(finished)
        sid = next((home / "sessions").iterdir()).name
        with terminal([reader, "--resume", sid], cwd, local) as (wait, send):
            wait(lambda b: b"fixture" in b)
            send(b"/undo\r")
            output = wait(
                lambda b: (
                    b"Undo these changes?" in b
                    or b"Nothing to undo" in b
                    or file.read_text() == "before"
                )
            )
            if b"Undo these changes?" in output:
                send(b"\x1b[B")
                time.sleep(0.1)
                send(b"\r")
                wait(lambda _: file.read_text() == "before")
        return file.read_text() == "before"
    finally:
        server.close()


def conflicts(results, exe, root, env, candidate):
    from fakes import FakeResponses, call, say

    cwd = root / "conflict-project"
    cwd.mkdir()
    home = root / "conflict-state"
    home.mkdir()
    path = cwd / "work.txt"
    path.write_text("base")
    command = "printf agent > work.txt"
    server = FakeResponses(
        [
            [call("bash", 1, command=command, description="Edit fixture")],
            [say("Edit finished")],
        ]
    )
    (home / "config.json").write_text(
        json.dumps(
            {
                "api_base": server.url,
                "model": "fixture",
                "projects": {str(cwd): "trusted"},
                "session_titles": "off",
                "progress_updates": False,
                "theme": "dark",
            }
        )
    )
    try:
        args = (
            [exe]
            + (["--allow-command", command] if candidate else [])
            + ["Edit a file"]
        )
        with terminal(args, cwd, {**env, "FREEHAND_HOME": str(home)}) as (wait, send):
            wait(lambda b: b"Edit finished" in b)

            def complete(_):
                for idx in (home / "sessions").glob("*/snapshots.json"):
                    rows = json.loads(idx.read_bytes())
                    if rows and rows[-1].get("end"):
                        return True
                return False

            wait(complete)
            path.write_text("later personal edit")

            def choose(text, yes, start):
                wait(lambda b: text in b[start:])
                if yes:
                    send(b"\x1b[B")
                    time.sleep(0.05)
                return send(b"\r")

            def conflict(yes):
                mark = send(b"/undo\r")
                mark = choose(b"Undo these changes?", True, mark)
                return choose(b"Overwrite those changes too?", yes, mark)

            mark = conflict(False)
            wait(lambda b: b"Ask anything" in b[mark:] or b"Kept" in b[mark:])
            results["rewind / refuse conflict"] = path.read_text()
            conflict(True)
            wait(lambda _: path.read_text() == "base")
            results["rewind / explicit overwrite"] = path.read_text()
            mark = send(b"/undo\r")
            choose(b"Put back your changes", True, mark)
            wait(lambda _: path.read_text() == "later personal edit")
            results["rewind / recover overwritten changes"] = path.read_text()
    finally:
        server.close()


def shared_session(results, exe, root, env, candidate):
    from fakes import FakeResponses, say

    cwd = root / "shared-project"
    cwd.mkdir()
    home = root / "shared-state"
    home.mkdir()
    server = FakeResponses(
        [[say("First reply")], [say("Reply from second process")], [say("Final reply")]]
    )
    config = {
        "api_base": server.url,
        "model": "fixture",
        "projects": {str(cwd): "trusted"},
        "session_titles": "off",
        "progress_updates": False,
        "theme": "dark",
    }
    (home / "config.json").write_text(json.dumps(config))
    local = {**env, "FREEHAND_HOME": str(home)}
    try:
        import subprocess

        with terminal([exe, "First question"], cwd, local) as (wait, send):
            wait(lambda b: b"Worked for" in b)
            directory = next((home / "sessions").iterdir())
            r = subprocess.run(
                [
                    exe,
                    "--resume",
                    directory.name,
                    "-p",
                    "Question from second process",
                    "--json",
                ],
                env=local,
                cwd=cwd,
                capture_output=True,
                text=True,
                timeout=8,
                check=False,
            )
            events = [json.loads(l) for l in r.stdout.splitlines() if l.startswith("{")]
            results["idle terminal / external continuation"] = [
                r.returncode,
                events[-1].get("status") if events else None,
            ]
            mark = send(b"Final question\r")
            expected = 3 if r.returncode == 0 else 2
            wait(
                lambda b: (
                    len(server.requests) >= expected
                    and (
                        b"Final reply" in b[mark:]
                        or b"Reply from second process" in b[mark:]
                    )
                )
            )
            last = server.requests[-1]["input"]
            results["idle terminal / synchronized model history"] = [
                len(server.requests),
                any(
                    "Reply from second process" in str(i.get("content", ""))
                    for i in last
                    if i.get("role") == "assistant"
                ),
            ]
    finally:
        server.close()
