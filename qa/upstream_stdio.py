"""Execute Microsoft's unmodified black-box ACP and full-screen tests against either executable.

The adapter changes the executable under test and supplies permission for the
specific local fixture commands. The assertions, fake servers and peer protocol
driver are the ones committed in Microsoft's reference tree.
"""

import argparse
import os
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

TESTS = [
    "initialize_validation_and_stdout",
    "prompt_bash_stream_and_reload",
    "cancel_running_command_and_continue",
    "session_mcp_stdio_is_real_private_and_literal",
    "image_and_embedded_context_survive_reload",
    "load_refreshes_only_session_mcp_names",
    "load_replays_a_history_longer_than_the_output_queue",
    "cancel_model_wait_and_stream_then_continue",
    "eof_during_a_command_stops_it",
    "two_prompts_run_concurrently_with_distinct_cwds_and_mcp",
    "cancel_while_waiting_for_model_response",
]


def main():
    ap = argparse.ArgumentParser(__doc__)
    ap.add_argument("--reference-tree", type=Path, required=True)
    ap.add_argument("--candidate", type=Path)
    ap.add_argument("--junit", type=Path, required=True)
    args = ap.parse_args()
    import pytest
    from compare_cli import PIN
    from freehand import session

    tree = args.reference_tree.resolve()
    assert (
        subprocess.check_output(
            ["git", "-C", tree, "rev-parse", "HEAD"], text=True
        ).strip()
        == PIN
    )
    plugins = []
    if args.candidate:
        exe = str(args.candidate.resolve())

        class Adapter:
            @pytest.fixture(autouse=True)
            def executable(self, monkeypatch):
                original = subprocess.Popen
                own = shlex.quote(exe)
                monkeypatch.setattr(session, "own_command", lambda: own)
                approved = [
                    "printf acp-demo > result.txt; printf running",
                    "echo $$ > command.pid; printf started; sleep 20; touch should-not-exist",
                    "sleep 20; touch should-not-exist",
                    own + " mcp call host echo " + shlex.quote('{"text": "from ACP"}'),
                    own + ' mcp call host echo "{}"; pwd > cwd.txt',
                ]

                def launch(argv, *a, **kw):
                    if isinstance(argv, list) and argv[:3] == [
                        sys.executable,
                        "-m",
                        "freehand",
                    ]:
                        flags = (
                            [
                                word
                                for cmd in approved
                                for word in ("--allow-command", cmd)
                            ]
                            if argv[3:4] == ["acp"]
                            else []
                        )
                        argv = [exe, *flags, *argv[3:]]
                    return original(argv, *a, **kw)

                monkeypatch.setattr(subprocess, "Popen", launch)

        plugins.append(Adapter())
    with tempfile.TemporaryDirectory(prefix="freehand-acp-suite-") as d:
        os.environ["HOME"] = d
        os.environ["FREEHAND_HOME"] = str(Path(d) / "state")
        os.environ["NO_PROXY"] = "*"
        args0 = [
            "-q",
            "--tb=short",
            "--disable-warnings",
            "-p",
            "no:cacheprovider",
            "--junitxml",
            str(args.junit.resolve()),
        ]
        cases = [str(tree / "tests/test_acp.py") + "::test_" + t for t in TESTS]
        screen_cases = [
            "shortcuts_can_be_paged_in_a_small_terminal",
            "small_terminal_setup_reaches_every_choice_and_shows_how_to_cancel",
            "a_task_after_freehand_is_the_first_message",
        ]
        if args.candidate:
            # Upstream expects an alternate-screen chat replay on exit. Rust keeps
            # the conversation in primary scrollback throughout the session.
            from inline_terminal import check
            check(args.candidate.resolve(), tree)
        else:
            screen_cases.append("quitting_gives_the_terminal_back_as_it_was")
        cases += [
            str(tree / "tests/test_fullscreen.py") + "::test_" + t
            for t in screen_cases
        ]
        return pytest.main(args0 + cases, plugins=plugins)


if __name__ == "__main__":
    sys.exit(main())
