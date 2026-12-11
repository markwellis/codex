# FreeHand mode in Codex

FreeHand mode is an opt-in Codex harness based on the paper’s short runtime
prompt, general-purpose Bash tool, editable working transcript and usage meter.
Codex supplies the session history, sandbox and approval flow. The mode exposes
one tool to the model, `bash`. See [the FreeHand
paper](https://arxiv.org/abs/2612.02442) and its [reference
implementation](https://github.com/microsoft/FreeHand).

## Run it

From this checkout, build and run the CLI with the feature enabled.

```fish
cargo run --manifest-path codex-rs/Cargo.toml -p codex-cli --bin codex -- --enable freehand
```

With a CLI built from this checkout on your path, run `codex --enable freehand`.
The fork uses the upstream `0.177.4` release line for model discovery and
identifies itself as `0.177.4-freehand.1` in `codex --version`. Older local
builds that report `0.0.0` receive a smaller ChatGPT model catalogue. Rebuild
the CLI from this checkout if GPT-6.2 Sol is missing from `/model`.

To enable it by default, add this to your Codex configuration.

```toml
[features]
freehand = true
```

The feature applies to regular user sessions. Codex uses a short default runtime
prompt for the mode and honours explicitly configured model instructions. See
[Codex configuration](docs/config.md#freehand-style-harness).

## Execution and approvals

The model receives a compact JSON schema for `bash` alongside the runtime
prompt. The tool definition is about 1.2 KB (down from 2.1 KB); all 11 arguments
and their behaviour are unchanged. The schema describes defaults and constraints
without repeating the workflow guidance in the prompt.

`bash` runs under the selected Codex-managed sandbox by default, even if an
execution-policy rule allows the command. Foreground calls support a working
directory, output limit and deadline in milliseconds (two minutes by default).
Poll a background call using its session ID. The terminal shows the command
without grouping it under Read, Search or List labels.

When a foreground command needs to run outside the sandbox, pass
`sandbox_permissions: "require_escalated"` and a `justification`. Codex applies
normal execution policy and routes approval requests to the configured reviewer
(`user` or `auto_review`). Human prompts explicitly say the command runs
outside the sandbox. Escalation cannot be combined with a transcript or
background execution, and cannot override a managed-sandbox requirement or
denied reads.

## Model-managed context

The model can set `transcript` to a sandbox-writable JSON path in a foreground
Bash call. Codex exports the working transcript as an array of native Responses
API items after any required approval and before Bash starts. After the command
succeeds, Codex checks the file and adopts valid changes for the next model
request. The tool also supports separate `context.export` and `context.import`
operations, and `context.summaries` for shortening individual shell outputs.
Standalone export is a sandboxed file write, not a command approval. Use a
fresh path in a private directory: the transcript can contain sensitive history,
and export can replace an existing writable file.

The model can drop or reorder earlier material, combine an investigation into an
assistant note, shorten a tool result, or add an inline screenshot. It keeps
retained commands paired with their results. Codex retains trusted instructions
and the latest user request, and saves accepted edits as a working-history
checkpoint in the session record. Malformed or invalid edits leave the current
working context intact.

The model can manage context while there is room in the window. Codex can
summarise at context-window exhaustion. Set `model_auto_compact_token_limit`
to configure an earlier threshold.

## Usage and caching

Codex appends the usage meter to the saved tool result. It reports context
tokens and capacity, elapsed time in the current turn, and thread token totals.
For the latest model request, it shows cache reads and writes in the token line.
It also shows a standard API cost estimate for that request when the model price
is available.

```text
last request cache: 1024 / 2560 input tokens cached, 512 written
```

In this example, the provider reported reusing 1,024 of the 2,560 input tokens
and writing 512 tokens to cache. Zero cached tokens means the provider reported
no cache reuse. When the response carries no usage figures, the meter marks
cache usage as unavailable.

There are two kinds of reuse to consider.

- **WebSocket continuation.** Codex can send only the new items with
  `previous_response_id` when the request extends the previous one. Saving the
  meter with its tool result preserves the earlier request sequence on ordinary
  Bash turns. Rewriting earlier transcript items can require a full input resend.
  See [the Codex continuation check](codex-rs/core/src/client.rs#L1865).
- **Provider prompt caching.** A full resend can still reuse an eligible cached
  prefix. An edit near the start of the transcript can remove most of that hit
  for the next request. Later calls can reuse the shorter transcript once it
  has been cached. See [OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)
  and [the paper’s transcript protocol](https://arxiv.org/html/2612.02442v2#A2).

## Verification

The initial FreeHand implementation was verified with Linux integration tests
covering sandbox enforcement, transcript rewriting, screenshot
insertion and rejection of malformed edits. A local WebSocket test checked
continuation across successive Bash calls and verified both zero and partial
cache-read figures in the meter. The Codex CLI was rebuilt and the core Clippy
check passed. The paper’s benchmark results and live provider cache-hit rates
remain unmeasured for this fork.

## Implementation references

| Area | Source |
| --- | --- |
| Mode selection and tool exposure | [Tool registry](codex-rs/core/src/tools/spec_plan.rs) |
| Shell tool arguments and dispatch | [FreeHand tool definitions](codex-rs/core/src/tools/handlers/unified_exec/freehand.rs) |
| Command approval policy | [Execution policy](codex-rs/core/src/exec_policy.rs) |
| Transcript file exchange and validation | [Transcript handler](codex-rs/core/src/tools/handlers/unified_exec/transcript.rs) |
| Runtime prompt and usage meter | [FreeHand session support](codex-rs/core/src/session/freehand.rs) |
