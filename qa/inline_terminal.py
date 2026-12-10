"""Rust-specific PTY regression for native scrollback and session approvals."""

import json
import os
import re
import tempfile
from pathlib import Path

from terminal_cases import terminal


def check(exe, reference_tree):
    import sys

    sys.path.insert(0, str(reference_tree / "tests"))
    from fakes import FakeResponses, call, say

    server = FakeResponses([
        [call("bash", 1, command="printf first > one", description="First command")],
        [say("FIRST_REPLY_MARKER")],
        [call("bash", 2, command="printf second > two", description="Second command")],
        [say("SECOND_REPLY_MARKER")],
        [call("bash", 3, command="printf forbidden > three", description="Fresh session")],
        [say("THIRD_REPLY_MARKER")],
    ])
    try:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cwd, home = root / "project", root / "state"
            cwd.mkdir()
            home.mkdir()
            (home / "config.json").write_text(json.dumps({
                "api_base": server.url, "auth": "none", "model": "fixture",
                "projects": {str(cwd): "trusted"}, "session_titles": "off",
                "progress_updates": False,
            }))
            env = {**os.environ, "FREEHAND_HOME": str(home), "NO_PROXY": "*"}
            with terminal([str(exe)], cwd, env, resizable=True) as (wait, send, resize):
                wait(lambda b: b"Ask anything" in b)
                send(b"first request\r")
                wait(lambda b: b"allow all for this session" in b)
                send(b"a\r")
                def prompt_after(b, marker):
                    return marker in b and b"Ask anything" in b.split(marker, 1)[1]

                wait(lambda b: prompt_after(b, b"FIRST_REPLY_MARKER") and (cwd / "one").exists())
                # The escaped spelling avoids matching the echoed command.
                send(b"!!for i in {1..65}; do echo row-$i; done; printf 'OLD_%s_MARKER\\n' LOG\r")
                wait(lambda b: prompt_after(b, b"OLD_LOG_MARKER"))
                mark = send(b"second")
                painted = len(wait(lambda b: b"second" in b[mark:]))
                resize(12, 45)
                after_shrink = len(wait(lambda b: b"second" in b[painted:]))
                resize(38, 110)
                wait(lambda b: b"second" in b[after_shrink:])
                send(b" request\r")
                raw = wait(lambda b: prompt_after(b, b"SECOND_REPLY_MARKER") and (cwd / "two").exists())
                assert b"allow all for this session" not in raw[mark:]
                assert b"\x1b[?1049h" not in raw and b"\x1b[3J" not in raw
                assert b"\x1b[2J" not in raw[mark:], "resize cleared the transcript"
                # A full-screen overlay can clear its own screen only.
                offset = send(b"?")
                raw = wait(lambda b: b"Keyboard shortcuts" in b[offset:])
                assert b"\x1b[?1049h" in raw[offset:]
                offset = send(b"\x1b")
                raw = wait(lambda b: b"\x1b[?1049l" in b[offset:])
                new = send(b"/new\r")
                wait(lambda b: b"\x1b[?2004l" in b[new:] and b"Ask anything" in b[new:].split(b"\x1b[?2004l", 1)[1])
                send(b"third request\r")
                wait(lambda b: b"allow all for this session" in b[offset:])
                send(b"n\r")
                wait(lambda b: prompt_after(b, b"THIRD_REPLY_MARKER"))
                assert not (cwd / "three").exists()
                send(b"/quit\r")
                raw = wait(lambda b: b"Session saved" in b)
                assert raw.count(b"FIRST_REPLY_MARKER") == raw.count(b"SECOND_REPLY_MARKER") == 1
                assert raw.count(b"OLD_LOG_MARKER") == 1
                # Either the mode was never changed, or it was restored.
                for mode, expected in [(1049, b"l"), (7, b"h"), (25, b"h"),
                                       (1000, b"l"), (1003, b"l"), (1006, b"l"), (2004, b"l")]:
                    changes = [state for numbers, state in re.findall(rb"\x1b\[\?([\d;]+)([hl])", raw)
                               if str(mode).encode() in numbers.split(b";")]
                    assert not changes or changes[-1] == expected, (mode, changes)
    finally:
        server.close()
