# Sandcastle event and result shapes (`@ai-hero/sandcastle@0.14.1`)

Answers tr3mulant/tidepool#4. Version is the one sandcastle-factory pins and has installed.

Sources:

- **Installed package** (primary): `sandcastle-factory/node_modules/@ai-hero/sandcastle/dist/`. Paths below are relative to that `dist/`. Bundle chunk names are content hashes and are only valid for 0.14.1.
- **Upstream source at the tag**: https://github.com/mattpocock/sandcastle/tree/v0.14.1/src (`run.ts`, `Orchestrator.ts`, `AgentStreamEmitter.ts`, `TextDeltaBuffer.ts`, `errors.ts`, `shutdownRegistry.ts`).

## 1. `AgentStreamEvent`

Type: `index.d.ts` lines 366–395. It is a three-variant union. Every variant carries `iteration` and `timestamp`:

| `type` | Fields | Fires when |
|---|---|---|
| `"text"` | `message: string`, `iteration: number`, `timestamp: Date` | A chunk of assistant text is flushed from the `TextDeltaBuffer` |
| `"toolCall"` | `name: string`, `formattedArgs: string`, `iteration: number`, `timestamp: Date` | The provider parser recognises a tool call |
| `"raw"` | `line: string`, `iteration: number`, `timestamp: Date` | Every stdout line from the agent CLI, verbatim, before parsing |

Where the events are built: `index.js` ~470–510 (`orchestrate`, upstream `Orchestrator.ts`).

**Details that matter for the protocol:**

- **Only fires in file logging mode.** `buildAgentStreamHandler` reads `onAgentStreamEvent` only when `logging.type === "file"` (`index.js` ~1102). With `{type: "stdout"}` the callback is never called. The default logging is file mode, with a path under `<cwd>/.sandcastle/logs/` (`index.d.ts` `RunOptions.logging`).
- **No event ids and no run id.** The only correlators are `iteration` (1-based) and `timestamp`. `timestamp` is a JS `Date` (`new Date()` at emit time), so `JSON.stringify` turns it into an ISO-8601 string.
- **Text is re-chunked.** Text deltas are buffered. A buffer is flushed when it contains `\n`, ends in `[.!?] `, reaches 80 chars, or 50 ms passes with no new text. It is also force-flushed before every toolCall and when the agent exits (`index.js` 145–190). As a result, `text` events do not line up with the model's own messages.
- **toolCall is lossy.** For Claude Code, a toolCall event is only created for `Bash`→`command`, `WebSearch`→`query`, `WebFetch`→`url`, `Agent`→`description`, `Skill`→`skill`, and only when that argument is a string (`chunk-SAQXFLO2.js` 330–366, `TOOL_ARG_FIELDS`). Edit, Read, Write and other tools produce **no** toolCall event and appear only in `raw`. `formattedArgs` holds that single field's value, not JSON.
- **`raw` comes first.** For each line, `raw` is emitted before the line is parsed into text or toolCall events. For Claude Code, each `raw` line is one `claude --print --verbose --output-format stream-json` JSON object (`chunk-SAQXFLO2.js` 1196–1211). This is the only place to see tool results, usage, and the `system/init` session id as they happen.
- **No lifecycle events.** None of these produce an `AgentStreamEvent`: run start or end, iteration start, hooks, sandbox ready, idle warnings, completion-timeout warnings, errors. Those go only to the log file through `Display`.
- **Callback errors are swallowed** (`index.js` 66–73 and ~1108). Emission is forked onto Effect fibers, and all forked emits are awaited when the agent exits (`Fiber.awaitAll` in `ensuring`). Order within a single iteration is preserved in practice, but this is not documented as a guarantee.
- Lines arriving after the iteration has settled (`settled` flag) are dropped (`index.js` ~297).

## 2. `RunResult`

Type: `index.d.ts` 717–754. Returned only when the run **succeeds**:

| Field | Type | Notes |
|---|---|---|
| `iterations` | `IterationResult[]` | One per iteration that ran |
| `completionSignal?` | `string` | The completion signal string that matched (default `<promise>COMPLETE</promise>`). `undefined` = hit `maxIterations` without a signal. **This is still a success, not an error** |
| `stdout` | `string` | Concatenated agent output across iterations (the `result` text if present, else the accumulated text) |
| `commits` | `{sha: string}[]` | Commits the agent made |
| `branch` | `string` | Branch worked on in the sandbox |
| `logFilePath?` | `string` | Set in file mode |
| `preservedWorktreePath?` | `string` | Set when the run succeeded but left uncommitted changes |
| `resume?`, `fork?` | `(prompt, opts?) => Promise<RunResult>` | Functions. Not serialisable |
| `output` | `T` / `string` | Only when `options.output` is given |

`IterationResult` (`index.d.ts` 418–429): `sessionId?`, `sessionFilePath?`, `usage?` (`IterationUsage`: `inputTokens`, `cacheCreationInputTokens`, `cacheReadInputTokens`, `outputTokens`), and `contextWindow?` (`{tokens, limit?}`).

## 3. Failure: `run()` throws, it does not return a failure result

- **Agent CLI exits non-zero** → `AgentError`, message `"<provider> exited with code N:\n<detail>"`. The detail is taken from the first non-empty source in this order: stderr, the stream `error`, the result text, the last 20 stdout lines (`index.js` 347–360).
- **Agent exits 0 but reported an error in its stream** (Claude `result` with `is_error: true`) → `AgentError` `"<provider> reported an error:\n…"` (`index.js` 361–366, `chunk-SAQXFLO2.js` ~400).
- **No output for `idleTimeoutSeconds`** (default 600) → `AgentIdleTimeoutError` (`index.js` ~270).
- **Completion signal seen but the process hangs** → force-completed after `completionTimeoutSeconds` (default 60). This counts as **success**, with a warning written to the log only (`index.js` ~258).
- Setup, hook, sandbox and git failures throw other tagged errors, for example `HookTimeoutError`, `ExecError` (a failing `onSandboxReady` command such as factory's ready-for-agent gate), `ContainerStartTimeoutError`, `WorktreeError`, `CommitCollectionTimeoutError`. The full list is `sandboxErrorTags` in `chunk-EM4QNWKF.js` ~285. Option validation throws plain `Error` before any work starts.
- **Wrapping:** `run()` awaits `Effect.runPromise` (`index.js` ~1426). On failure, `runPromise` rejects with an Effect **`FiberFailure`** (`chunk-JEQ4IVQM.js` 14355–14437). That is an `Error` with `name` = `"(FiberFailure) AgentError"` (or another tag) and `message` = the tagged error's message. The original tagged error sits in the `Cause` under `Symbol.for("effect/Runtime/FiberFailure/Cause")`. A caller that wants a stable machine-readable kind should parse `name`, or unwrap the cause. `instanceof AgentError` does not work, and those classes are not exported anyway. `StructuredOutputError` is the exception: it is thrown as-is, because it comes after `runPromise` (`index.js` 908, 1430–1470).
- When the run fails in file mode, the error is also written to the log file (`tapError`, `index.js` ~1418). The worktree is kept on failure.

## 4. Cancellation

- **`RunOptions.signal?: AbortSignal`** (`index.d.ts` 684–696):
  - If the signal is already aborted, `run()` rejects at entry.
  - An abort mid-iteration kills the agent subprocess (`abortDeferred` races the exec, `index.js` ~283, 383).
  - The signal is also checked between iterations.
  - On abort, `run()` rejects with **`signal.reason` itself**, not wrapped: the `catch` in `executeRun` calls `signal.throwIfAborted()` (`index.js` ~1428).
  - The worktree is kept, and its path is printed to stderr.
- **OS signals:** `shutdownRegistry` installs `SIGINT` and `SIGTERM` handlers while resources are live (`chunk-EXYXBRCX.js`, upstream `shutdownRegistry.ts`). The handler runs teardowns, then calls `process.exit(1)`. For Docker, the teardown force-removes the container synchronously (`chunk-WYOGXC72.js` 206). For the worktree, it prints `Worktree preserved at …`. No RunResult is produced and no error is thrown: the process just exits 1.
- sandcastle-factory's `work.ts` currently passes **no** `signal` and **no** `logging`. So today a daemon can only cancel with SIGTERM to the child (exit 1, container removed), and nothing calls `onAgentStreamEvent`.

## Implications for the daemon ↔ Worker protocol (input to the later decision)

- The Worker (`work.ts`) has to add `logging: {type: "file", path, onAgentStreamEvent}` and write its own JSONL envelope. Sandcastle provides neither a run id nor sequence numbers, so the Worker must add them.
- Lifecycle and terminal events (started, completed with RunResult minus functions, failed with error tag and message) also have to come from the Worker: sandcastle only reports them through the returned promise or rejection.
- For rich tool visibility, forward `raw`, or parse it. `toolCall` misses most Claude tools.
- Cancellation: SIGTERM works without any Worker changes. Wiring `process.on("SIGTERM")` to an `AbortController` would give a cleaner rejection, but sandcastle's own SIGTERM handler will also fire and `process.exit(1)` once it has registered teardowns.
