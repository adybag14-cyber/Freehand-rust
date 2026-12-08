# Terminal CLI coverage

Reference revision [microsoft/FreeHand@7c8013e](https://github.com/microsoft/FreeHand/tree/7c8013e2336638d87c8cbb46d8897c3ddb83b8c8). This record covers terminal and headless use, editor integration and MCP. The implementation uses Rust. The comparison includes observable behavior as well as accepted command names.

| Upstream area | Native implementation and verification | Open differences |
| --- | --- | --- |
| Default terminal and `-p`, stdin, JSON Lines | A running binary is exercised against fixture providers. Windows ConPTY smoke covers a reviewed command and its result. The editor supports Emacs/Vi bindings, history search, completion and multiline input. | The terminal presentation, key map and in-flight editing differ from the upstream prompt_toolkit UI. |
| Bash tool, meter, editable context | The prompt, tool definition and starting prices derive from the pinned source. Tests cover process-tree timeout, working directory, partial replies, context adoption and rejected-edit rollback. | Interactive commands require review. Headless and editor runs accept literal authorized commands. |
| Login, logout, status, check, models | Browser OAuth/PKCE, token refresh, API key storage, multiple accounts, catalog sync, Azure/Bedrock routing, and Google ADC via a Rust library. Model and shell round trips run through the normal harness. | Service-specific live account and subscription tests require credentials. Full model-discovery and sign-in error recovery differ by service. |
| Copilot | Optional Microsoft Rust SDK 2.0.6. Uses the native runtime for device login, managed settings, history import and a single model turn. A local runtime handshake can be tested without signing in. | Live subscription, model access and device sign-in remain unverified. |
| Providers | OpenAI Responses, OpenAI-compatible Chat Completions and Anthropic Messages over HTTP, with SSE, tool assembly, usage and provider-native transcripts. Optional tool-free context summaries and progress reminders. | WebSocket mid-turn steering and transport-failover parity remain open. |
| Sessions, fork, resume, export, trash | Per-session lock, atomic checkpoint, ID-prefix lookup and current-directory continuation. Markdown and HTML export. Fork keeps the original history. | Upstream cross-version session migration and all fork/rewind UI behaviors have not been certified. |
| Workspace diff and undo | Content-addressed per-turn file snapshots, ignore filters, size limits, three-way merge for later edits and conflict detection. | Snapshot storage differs from upstream's private Git repository. Symlink restoration is excluded. |
| Trace, stats, doctor, gc, update | Request body reconstruction and SHA-256 verification, usage aggregation, Bash/config checks, cleanup preview, and Cargo update. | Trace and snapshot disk formats differ. |
| Skills, commands, hooks | User and trusted-project instructions, skill discovery, Markdown commands with argument expansion, environment filtering and four lifecycle hooks. | Picker presentation differs. |
| MCP | stdio and HTTP, pagination and tool calls. Persistent stdio servers use an authenticated local broker. | Legacy daemon socket layout is not shared. |
| ACP v1 | Native subprocess sessions, streamed updates, text and inline image input, cancellation, history reload and per-session concurrency control. | Client-provided MCP bindings and complete history replay remain open. |
| Additional interfaces | The selected scope is CLI. | Browser workbench and Electron desktop application are separate upstream products. |

The regression suite runs with `cargo test --locked`. It uses local models of the wire protocols and real subprocesses. A passing suite demonstrates these cases and does not certify full upstream parity.
