# Freehand Rust

A native Rust port of the terminal CLI from Microsoft's [Freehand](https://github.com/microsoft/FreeHand/tree/114545c3dfeaaa4c89a002c44178c88658ffd7d1). The model receives the original system prompt, one Bash tool, an editable transcript and a usage meter. The terminal, session store, HTTP clients, authentication and command runner are Rust. This independent project is maintained by [adybag14-cyber](https://github.com/adybag14-cyber).

## Install

Download the archive for your OS and CPU from the [latest GitHub Release](https://github.com/adybag14-cyber/Freehand-rust/releases/latest).

| Operating system | x64 | ARM64 |
| --- | --- | --- |
| Windows | `windows-x64.zip` | `windows-arm64.zip` |
| macOS | `macos-x64.tar.gz` (Intel) | `macos-arm64.tar.gz` (Apple silicon) |
| Linux | `linux-x64.tar.gz` | `linux-arm64.tar.gz` |

Asset names start with `freehand-v<VERSION>-`. Extract the archive. In PowerShell run `.\freehand.exe --version`. On Linux or macOS run `./freehand --version`. Each release includes `SHA256SUMS` for checking downloads. Bash is required to run shell commands. On Windows, install [Git for Windows](https://gitforwindows.org/). Set `FREEHAND_BASH` if Bash is in a custom location.

To build from source with a stable Rust toolchain:

```sh
cargo install --locked --git https://github.com/adybag14-cyber/Freehand-rust
freehand doctor
```

The [Rust CLI workflow](https://github.com/adybag14-cyber/Freehand-rust/actions/workflows/ci.yml) publishes a version when a maintainer pushes a `v<VERSION>` tag matching `Cargo.toml`, or selects **Run workflow** on the default branch. It tests the six native builds, runs the extracted executable on each platform and verifies the uploaded checksums before publishing.

## First session

From the directory where you want to work, run:

```sh
freehand login
freehand
```

`freehand login` opens the ChatGPT browser sign-in flow. Use `freehand login openai` or `freehand login anthropic` to enter an API key at a hidden prompt. The CLI also reads `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`. To use Anthropic, select it with `--provider anthropic`. To check your credentials against a live provider, run `freehand check` with your provider options.

The terminal shows each proposed Bash command and its working directory. Press `y` to allow it once, `a` to allow all Bash commands for the current session, or Enter to deny it. The session choice resets when you open a different conversation or restart Freehand. To start a terminal, headless run, or ACP server with commands already approved, pass `--allow-all-commands`. Commands run with your OS account's permissions and still go through any configured `pre_bash` hook. For a narrower grant, repeat `--allow-command` with an exact command string.

Chat and displayed command output stay in your terminal's normal scrollback when you resize the window or dismiss a menu. Use `freehand -c` to resume a saved conversation, including its recorded tool results.

```sh
freehand -p "Explain the current Git status" --allow-command "git status --short"
freehand -c -p "Summarize that in a sentence" --json
git diff | freehand -p -
```

For a local OpenAI-compatible server, specify its URL and a model it serves. Use `--auth none` for a keyless endpoint. For a hosted gateway, use `--api-key-env YOUR_GATEWAY_KEY` and set that variable in your shell.

```sh
freehand --provider openai-chat --api-base http://127.0.0.1:8000/v1 --auth none models
freehand --provider openai-chat --api-base http://127.0.0.1:8000/v1 --auth none --model YOUR_MODEL
```

## Working with sessions

| Command | Action |
| --- | --- |
| `freehand trust` | Include this project's instructions and skills in new sessions. Use `--revoke` to remove trust. |
| `freehand skills` | Show the user and trusted-project skills available here. |
| `freehand sessions` | List sessions in this directory. Add `--all` for other directories. |
| `freehand -c` | Continue the latest session here. |
| `freehand --resume ID` | Open a session by ID or unique prefix. Add `--fork` for a copy. |
| `freehand sessions export ID -o chat.html` | Export the transcript as HTML. Use a `.md` filename for Markdown. |
| `freehand sessions rm ID` | Delete the selected saved session and its request trace. The interactive session picker can move sessions into the local trash. |
| `freehand stats` | Compare recent Freehand, Codex and Claude Code token use. Add `--days N` or `--by-model`. |
| `freehand status` | Show whether credentials are available. |

Type `/help` in a session to see interactive commands. A bare assistant reply ends a turn. With `-p`, stdout contains the final answer and activity goes to stderr. With `--json`, stdout contains JSON Lines including session, model call, text, tool and result events. All three HTTP protocols support streamed text. Chat Completions reassembles tool-call fragments, and Anthropic preserves signed thinking blocks.

## Storage and configuration

New installations use `~/.freehand`. When only an older `~/.freehand-rust` directory exists, the CLI keeps using it. Set `FREEHAND_HOME` to choose a directory explicitly. The binary stores API keys and OAuth tokens in `auth.json` in that directory. Point it at a private directory accessible to your user account. On Unix, credential files are created with mode 0600. On Windows they inherit the directory's ACL.

Global defaults live in `config.json`. Each session stores its provider settings, prompt, logs and `transcript.json`. The transcript uses the provider's native message format in an object with an `items` array. The agent can edit this file during a command. The next request incorporates the edit and the completed tool result. Invalid JSON restores the previous transcript. When the provider rejects an edited transcript, the CLI retries with the previous context.

Example config for a local server:

```json
{
  "provider": "openai-chat",
  "api_base": "http://127.0.0.1:8000/v1",
  "model": "your-installed-model",
  "auth": "none",
  "bash_timeout_s": 120
}
```

Set `max_turns` or `stream` in a sessionÃ¢â‚¬â„¢s own `config.json` to override the runtime limit or transport for that session. `freehand status` and `freehand doctor` return a nonzero exit status when the selected credentials are missing.

The usage meter tracks provider-reported token counts. Cost estimates use upstream's prices at the reference revision or a custom `pricing_per_token` object in the config. Unknown prices are reported as unknown. The full output of each shell command stays in the session's log directory when the transcript excerpt is truncated.

## MCP

Register a stdio server by giving its executable and arguments after `--`, or register a streamable HTTP endpoint with `--url`. Server definitions live in your global config. Header and environment values can reference an environment variable as `${NAME}`.

```sh
freehand mcp add docs --url https://example.org/mcp
freehand mcp tools docs
freehand mcp tools docs TOOL_NAME
freehand mcp call docs TOOL_NAME '{}'
freehand mcp remove docs
```

## Port coverage

The [CLI coverage record](CLI-PARITY.md) tracks the command surface and behavior against the pinned Microsoft revision. The port includes a native terminal editor, workspace snapshots and undo, request tracing, optional compaction, cloud service presets, and an ACP v1 stdio adapter. The Linux comparison runs both executables and records 196 observations across the 14 upstream terminal/editor subcommands and default terminal. Rust 0.3.0 matches 195. It requires explicit authorization for a model-selected Bash command. The browser and Electron workbenches are separate upstream interfaces.

The optional Copilot integration uses Microsoft's Rust SDK 2.0.6. Build with `cargo install --locked --git https://github.com/adybag14-cyber/Freehand-rust --features copilot-bundled` for the SDK-managed runtime, or use `--features copilot-sdk` and set `FREEHAND_COPILOT_LIBRARY` to the matching native runtime library. GitHub's CI executable includes the local-runtime adapter. Then run `freehand login copilot`. The SDK keeps its sign-in in its own directory and enforces managed-policy checks before and after each model turn.

`freehand login --help` lists the region, resource, project and deployment options. Use `freehand models --sync` to refresh context windows and prices, `freehand trace --verify` to check recorded requests, and `freehand gc --dry-run` to preview storage cleanup. An editor can launch `freehand acp` and communicate over stdin/stdout.


## Build and verify

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

The terminal queues new messages while a model works. On supported Responses connections, WebSocket steering can deliver an instruction during the current response. Use Esc or Ctrl-C to stop a turn, press Esc twice for rewind, Ctrl-F for conversation search, Ctrl-O for tool outputs, and Alt-P for the model picker. Paste an image with Ctrl-V or type its quoted path.

The integration tests run the compiled CLI against local scripted HTTP servers and real Bash processes. They cover provider request formats, transcript edits and recovery, session operations, command review, timeouts and MCP. The browser sign-in test exercises a loopback callback with a simulated identity provider. CI runs on Windows, Linux and macOS.

## License

The [original MIT license](LICENSE) and Microsoft Corporation copyright are preserved. The prompt, Bash tool schema, initial pricing, shortcut and command help text, and export stylesheet come from the pinned upstream revision.
