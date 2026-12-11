# Configuration

For basic configuration instructions, see [this documentation](https://developers.openai.com/codex/config-basic).

For advanced configuration instructions, see [this documentation](https://developers.openai.com/codex/config-advanced).

For a full configuration reference, see [this documentation](https://developers.openai.com/codex/config-reference).

## Lifecycle hooks

Admins can set top-level `allow_managed_hooks_only = true` in
`requirements.toml` to ignore user, project, and session hook configs while
still allowing managed hooks from requirements and managed config layers. This
setting is only supported in `requirements.toml`; putting it in `config.toml`
does not enable managed-hooks-only mode.

## FreeHand-style harness

Run `codex --enable freehand`. To enable it for new sessions, set the feature in
`config.toml`.

```toml
[features]
freehand = true
```

The mode uses a short runtime prompt and one model tool. `bash` runs scripts
with the selected Codex sandbox. Foreground commands accept a working directory,
an optional deadline in milliseconds and an output limit. There is no default
deadline. Start a background command with `background: true` and poll it with its
`session_id` in the same `bash` tool.

For a foreground command that needs to run outside the sandbox, set
`sandbox_permissions: "require_escalated"` and provide a `justification`.
Codex applies normal execution policy and sends any approval request to the
configured reviewer. Escalation is unavailable when the session requires an
active sandbox or the environment has denied reads. Background commands and
transcript operations remain sandboxed.

For a foreground Bash command, set `transcript` to a writable JSON file path.
Codex writes the editable working transcript before the command and adopts valid
edits after it succeeds. The model can prune or reorder earlier material, insert
assistant notes, and add screenshots as inline image messages. It can also
export and import separately with `context.export` and `context.import`, or
summarise individual shell outputs with `context.summaries`.

Codex saves accepted edits in the session, retains the latest user request and
supplies trusted instructions separately. Invalid edits leave the current
working context intact. Automatic summarisation is reserved
for context-window exhaustion unless you configure `model_auto_compact_token_limit`.
The model receives context usage, token totals, elapsed time and a standard API
price estimate for supported models. The terminal status line shows context and
token usage, plus the thread cost when the account provides it.
