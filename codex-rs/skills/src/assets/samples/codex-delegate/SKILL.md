---
name: codex-delegate
description: Run a separate local Codex worker for a delegated task or review using the same executable and harness mode as the current session.
---

Use the running Codex executable, not `codex` from `PATH`. On Linux, if `ps -p 1 -o comm=` identifies Codex inside its sandbox, `readlink /proc/1/exe` gives its path. Otherwise use the known launch path or ask for it. Keep the same `CODEX_HOME`, profile and provider if known.

Use the same binary to look up model IDs and reasoning levels:

```bash
"$bin" debug models | jq -r '.models[] | [.slug, ([.supported_reasoning_levels[]?.effort] | join(","))] | @tsv'
```

`debug models` reads the configured catalogue. `debug models --bundled` works offline but does not confirm account access. Use the exact slug and effort; don't guess from the display name.

Use `exec` for a one-shot prompt; `-p` selects a profile. Example for a read-only review in FreeHand with Astra Max:

```bash
"$bin" exec --enable freehand --sandbox read-only \
  -m gpt-6.2-astra -c 'model_reasoning_effort="max"' \
  'Review the current diff for correctness. Do not edit files.'
```

In standard mode, don't enable FreeHand; pass `--disable freehand` if needed to override the fork's config. Use the requested model and effort, or match the current session's if known. This is a separate session: pass the task and any needed context. If the run is rejected, report the error rather than silently switching binaries, modes or models.
