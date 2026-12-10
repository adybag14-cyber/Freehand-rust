# Terminal CLI compatibility

The comparison runs the installed Microsoft Freehand executable and the compiled Rust executable on the same inputs. The reference is [Microsoft Freehand 0.1.4 Preview at 114545c](https://github.com/microsoft/FreeHand/tree/114545c3dfeaaa4c89a002c44178c88658ffd7d1). The scope includes the default interactive terminal, headless mode and the 14 terminal and editor subcommands. The upstream `web` launcher, browser workbench and Electron app are outside that scope.

| Linux executable comparison | Matching observations | Observations compared |
| --- | ---: | ---: |
| [Previously published Rust port](https://github.com/adybag14-cyber/Freehand-rust/tree/9badf4b989dc320e82f94661ed86d4b337446f40) | 62 | 196 |
| Rust 0.3.0 | 195 | 196 |

The remaining observed difference is shell authorization. When the model requests a fixed command that writes a marker in a temporary project, Microsoft executes it by default. Rust leaves the marker absent until the user approves that exact command. The comparison fails if this difference disappears or if any other observation differs. The installed Rust executable uses no Python interpreter or Python components.

## What the comparison exercises

| Area | Evidence from the running programs |
| --- | --- |
| Headless prompts and providers | The same scripted Responses, Chat Completions and Anthropic servers receive requests from both binaries. The suite examines streamed replies, completed items, tool arguments and output, edited context, refusals, usage, exit status and saved state. A local Bash subprocess makes observable file changes. |
| Sessions and persistent data | List, continuation, fork, export and removal use real session directories. Each implementation verifies the other's request trace and undoes a file change from the other's private Git checkpoint. An idle terminal accepts a continuation written by a second process. |
| Interactive terminal | A pseudo-terminal drives commands, trust, help, conflict handling, confirmed overwrite and recovery. Microsoft's full-screen tests also check startup, terminal restoration and shortcut navigation on a small screen. |
| ACP and MCP | A real editor-protocol peer drives stdio sessions, cancellation, reload, concurrent prompts, image inputs, large history replay and session-specific MCP servers. An actual MCP server process handles fixture calls. |
| Authentication and maintenance | The tests run login presets, loopback browser grants and logout, model discovery, status, doctor, stats, skills, trust, check, update and garbage collection. Update runs against a disposable package-manager executable so no installed package is changed. |

The 196 observations are individual comparisons. Some compare entire JSON structures or stdout, stderr and exit status together. Others compare selected fields or filesystem effects. Paths, elapsed times and generated identifiers vary between runs. The [comparison code](qa/compare_cli.py) shows the normalization for each case. The JSON artifact records both observed values, the pinned Microsoft revision, the Rust revision and the candidate binary's SHA-256.

The suite runs 11 of Microsoft's ACP subprocess tests on each executable. It runs four upstream full-screen tests on the reference. Rust 0.3.1 runs the three shared overlay and startup cases and a Rust-specific PTY test for keeping chat and logs in native scrollback. That test shrinks and grows the terminal with a draft in progress, opens and closes a menu, and checks session-scoped command approval. [Test adapter](qa/upstream_stdio.py) · [Inline terminal regression](qa/inline_terminal.py)

## Reproduce on Linux

Run these commands from the Rust checkout with Git, Bash, Python 3.11 or newer, a Rust toolchain and a working terminal available.

```sh
git clone https://github.com/microsoft/FreeHand.git .reference-freehand
git -C .reference-freehand checkout --detach 114545c3dfeaaa4c89a002c44178c88658ffd7d1
test_env=$(mktemp -d)
python3 -m venv "$test_env/venv"
py="$test_env/venv/bin/python"
"$py" -m pip install ./.reference-freehand pytest
cargo build --release --locked --features copilot-sdk
"$py" qa/compare_cli.py --reference-tree .reference-freehand \
  --reference "$test_env/venv/bin/freehand" --candidate target/release/freehand \
  --candidate-revision "$(git rev-parse HEAD)" --report "$test_env/comparison.json"
"$py" qa/upstream_stdio.py --reference-tree .reference-freehand --junit "$test_env/microsoft.xml"
"$py" qa/upstream_stdio.py --reference-tree .reference-freehand --candidate target/release/freehand --junit "$test_env/rust.xml"
```

[GitHub Actions](https://github.com/adybag14-cyber/Freehand-rust/actions/workflows/ci.yml) tests the same Ubuntu 22.04 release executable that it distributes, and uploads the JSON and both JUnit files as `cli-parity`. Windows, Linux and macOS also build the release executable and run the native Rust suite with the Copilot SDK feature.

## Verification limits

The comparison uses loopback providers and an isolated home for each process. Live subscription login, provider-specific model entitlements, production ChatGPT WebSocket behavior, every historical session format and every terminal emulator remain unverified. The native WebSocket tests use a local server. The Rust terminal has its own renderer, and the persistent MCP daemon uses its own transport. The measured results do not establish complete behavioral equivalence.
