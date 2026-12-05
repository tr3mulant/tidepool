# Talking to a captain (Sandcastle resume turns)

Answers tr3mulant/tidepool#19 (map #17). Research date: 2026-12-05. Builds on sandcastle-factory `docs/research/rust-orchestrator-ui.md` (branch `research/rust-orchestrator-ui`, §1 "Session resume", §5, §8); not repeated here.

Sources:

- **SC** = `@ai-hero/sandcastle@0.14.1`, the version sandcastle-factory has installed. TypeScript sources read from the `sourcesContent` of the installed sourcemaps (`sandcastle-factory/node_modules/@ai-hero/sandcastle/dist/*.js.map`), so paths are upstream `src/` paths: `https://github.com/mattpocock/sandcastle/blob/v0.14.1/src/<file>`. Line numbers are from those sources. Public types: `dist/index.d.ts`.
- **SC19** = `@ai-hero/sandcastle@0.19.0` (latest on npm today), `npm pack`, spot-checked only.
- **Factory** = sandcastle-factory `main`: `src/work.ts`, `src/run-plan.ts`, `src/factory-layer.Dockerfile`, `prompts/work-issue.md`.
- **CC docs**: [headless](https://code.claude.com/docs/en/headless), [CLI reference](https://code.claude.com/docs/en/cli-reference), [Agent SDK: send messages to a running agent](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode).

## Answer

1. **No. A running Sandcastle run cannot take user input.** Claude Code itself can (`--input-format stream-json`), but Sandcastle writes the prompt to the agent's stdin and closes it. The only things a caller can do mid-run are abort it or watch it.
2. **Talking to a captain = one resume turn per message**, each a `claude --print --resume <id>` inside a sandbox. Sandcastle gives two shapes:
   - `run()` / `RunResult.resume()`: every turn is a **fresh worktree checkout + fresh container + all `onSandboxReady` hooks again**; only the session JSONL and the branch carry over.
   - `createSandbox()` + `sandbox.run({resumeSession})` / `SandboxRunResult.resume()`: **container and worktree stay warm**, hooks run once, a turn is just "copy session in, `docker exec claude`".
3. **Turn start cost**: warm sandbox ≈ Claude Code start-up + first model call. Cold `run()` turn adds container start (~0.1–0.2 s measured), git setup, the factory's hooks (Claim Gate + dependency install: seconds to minutes), and every `run()` ends with a **~10 s `docker stop`** (measured) because the image's PID 1 is `sleep infinity`.
4. **Factory today can't resume at all** without changes: `work.ts` doesn't surface the session id, and re-running its hooks would fail the Claim Gate on turn 2.

**Recommendation:** a captain is one long-lived Worker process holding a `createSandbox()` handle; each user message becomes `sandbox.run({ agent, prompt, resumeSession })`; `close()` when the Task ends or idles out. Use `run({ resumeSession })` only as the cold fallback after the Worker process has died (the session JSONL is on the host, so nothing is lost but the warm container).

## 1. Can a running run take input? No

| Layer | Evidence |
|---|---|
| Claude Code CLI **can** | `--input-format`: "Specify input format for print mode (options: `text`, `stream-json`)"; `--replay-user-messages` "Re-emit user messages from stdin back on stdout … Requires `--input-format stream-json`" ([CLI reference](https://code.claude.com/docs/en/cli-reference)). Agent SDK: "A message you send during tool calls reaches Claude after those tool calls finish … If the turn ends first, Claude starts a new turn for it", plus `interrupt()` ([streaming input](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode)). |
| Sandcastle builds a one-shot command | `buildClaudePrintCommand` returns `claude --print --verbose … --output-format stream-json --model … [--resume <id>] [--fork-session]` with `stdin: prompt`. No `--input-format` (SC `AgentProvider.ts` 1739–1770). |
| …and closes stdin | Docker provider: `proc.stdin?.write(stdin); proc.stdin?.end();` (SC `sandboxes/docker.ts` 306–325). Documented: "Stdin payload — piped to the child process and then closed" (SC `createSandbox.ts` 288). |
| No push API | `RunOptions`, `SandboxRunOptions` have no message channel. Mid-run control is `signal` only: "Aborting mid-iteration kills the in-flight agent subprocess"; worktree preserved (`index.d.ts` `RunOptions.signal`). |
| `interactive()` isn't it | Launches the agent's TUI for a human at a terminal ("The user sees the agent's TUI directly", `index.d.ts` `interactive`); `buildInteractiveArgs` drops `--print`/stream-json (SC `AgentProvider.ts` ~1820). No headless channel, no `AgentStreamEvent`s. |
| Still true in 0.19.0 | SC19 adds `extraArgs` to the claude provider, but the docker exec still `stdin.end()`s after the prompt (SC19 `dist/chunk-G2LJ7FKJ.js` 232). Passing `--input-format stream-json` through `extraArgs` would only change how the single prompt is parsed. |

Also: the factory prompt says "Nobody can answer questions" (`prompts/work-issue.md` line 3), and a blocked agent hands off via the `ready-for-human` label (line 29). That remains the v1 "captain needs input" path.

Getting true mid-run input would mean bypassing Sandcastle's agent invocation (own `docker exec -i claude -p --input-format stream-json …` with stdin held open, via `Sandbox.exec`'s handle or outside Sandcastle). Not recommended: it gives up Sandcastle's stream parsing, idle/completion timers and session capture, for latency the resume path mostly doesn't lose (a message sent mid-turn waits for the current tool calls anyway, per the SDK note above).

## 2. What a resume turn is, mechanically

Per iteration, `orchestrate` (SC `Orchestrator.ts`):

1. `factory.withSandbox(...)` (416–417) → for `run()`: create worktree, start container, git setup + `onSandboxReady` hooks (`SandboxLifecycle.ts` 138–175).
2. If resuming: `sessionStorage.resumeIntoSandbox` copies `~/.claude/projects/<encode(hostRepoDir)>/<id>.jsonl` from the host into the sandbox's `~/.claude/projects/…`, rewriting `cwd` fields (`Orchestrator.ts` 437–460; `AgentProvider.ts` `resumeClaudeIntoSandbox`).
3. Run `claude --print … --resume <id>` (prompt on stdin).
4. "Capture session while sandbox is still alive": copy the JSONL (and subagent transcripts, best-effort) back to the host (`Orchestrator.ts` 587–612). Session id comes from the stream's init line; exposed as `RunResult.iterations[n].sessionId` / `.sessionFilePath`.
5. Release: container removed, worktree removed if clean.

Host store path: `join(homedir, ".claude", "projects", encodeProjectPath(cwd), id + ".jsonl")` (SC `SessionStore.ts` 113–120), where `cwd` is the run's `cwd` (the factory's clone, `.repos/<owner>/<repo>`). Resume pre-check fails fast if that file is missing (SC `resumePrecheck.ts`). `resumeSession` is "Incompatible with maxIterations > 1" (`index.d.ts` `RunOptions`); the factory uses `maxIterations: 1`.

The two shapes:

- **`RunResult.resume(prompt)`** = `run({ ...options, promptArgs: undefined, output: undefined, prompt, promptFile: undefined, maxIterations: 1, resumeSession: lastIteration.sessionId })` (SC `run.ts` `followUpRun`, 643–670). Same `hooks`, same `branchStrategy`, a whole new `run()`.
- **`SandboxRunResult.resume(prompt)`** "re-enter[s] the same long-lived sandbox … so the container and worktree stay warm" (SC `createSandbox.ts` 451–500). `orchestrateOnSandbox` passes no `hooks` (576–592); hooks ran once in `createSandbox` (`runOnSandboxReadyHooks`, 1016/1106).

Both closures live in the Node process. Once the Worker process exits, the next turn must call `run({ resumeSession: <id> })` or `sandbox.run({ resumeSession })` with an id the orchestrator stored.

## 3. What survives between turns

| State | `run()` turn (cold) | `createSandbox` turn (warm) |
|---|---|---|
| **Conversation (session JSONL)** | Yes: on host, copied in before / out after each turn | Yes (same copy in/out, container also still has it) |
| **Branch + commits** | Yes: `branchStrategy: {type:"branch"}` reuses an existing branch ("Only used when the branch doesn't already exist", `index.d.ts`); pushed branch is on GitHub | Yes |
| **Worktree** | Removed if clean, preserved if dirty (`SandboxFactory.ts` `cleanupWorktree` 172–215). Next turn: a clean existing worktree is reused and fast-forwarded from `origin/<branch>`; a dirty one is reused "with a console warning" (`WorktreeManager.ts` 405–418) | Kept until `close()` |
| **Uncommitted changes** | Only via the preserved dirty worktree | Yes |
| **Container** (installed deps, `/tmp`, background processes, the agent's `~/.claude` beyond the session file) | **No**: `close()` → `docker stop` + `docker rm` (`sandboxes/docker.ts` 408–411, `DockerLifecycle.ts` 191–198); next turn `docker run -d` a new one (`DockerLifecycle.ts` 154–184) | Yes, until `close()` |
| **Hooks' effects** (factory: Claim Gate, `gh auth setup-git`, `npm ci`/`composer install`) | Re-run every turn | Ran once |
| **Process-level `resume` closure** | Only while the Worker process lives | Only while the Worker process lives |

Unverified: whether ignored files in the worktree (e.g. `node_modules` installed by a hook into the bind-mounted worktree) count as "uncommitted" for `hasUncommittedChanges`; if not, a clean `run()` turn deletes them with the worktree.

## 4. How long a turn takes to start

Measured on this host (Docker 29.10.1, `node:26-trixie-slim`, `--entrypoint sleep … infinity`, 3 runs):

| Step | Time |
|---|---|
| `docker run -d` | 0.12–0.21 s |
| `docker stop` | **10.15 s** every time: `sleep` as PID 1 ignores SIGTERM, so Docker waits its 10 s default then SIGKILLs. The factory image has `ENTRYPOINT ["sleep", "infinity"]` (Factory `src/factory-layer.Dockerfile` 32; SC19 templates too) and SC's `runFlags` adds no `--init`. |

Inferred cost per turn (not measured end to end):

| | Cold `run()` turn (as factory is wired) | Warm `createSandbox` turn |
|---|---|---|
| Image build in `work.ts` | "a second or so" cached (base doc §4) | none (once per Worker) |
| Worktree create/reuse + container start | < 1 s + git | none |
| In-sandbox git setup | ≤ 10 s timeout each (`Timeouts.gitSetupMs`); typical not measured | none |
| `onSandboxReady` hooks | `gh` calls + dependency install: seconds to minutes (600 s timeout, `work.ts`) | none |
| Session copy in | file copy (size grows with the conversation) | same |
| Claude Code start-up + first model call | seconds, not measured; `--bare` would cut start-up but "does not read `CLAUDE_CODE_OAUTH_TOKEN`" / "never reads OAuth credentials" ([headless](https://code.claude.com/docs/en/headless)) | same |
| Teardown before `run()` resolves | **+~10 s** `docker stop`, plus capture | none until `close()` |

So a warm turn is dominated by Claude Code start-up and the model; a cold one by the dependency install and the 10 s stop.

## 5. Factory-specific blockers (for whoever wires this)

- **Claim Gate fails on resume.** Every `run()` re-runs `onSandboxReady`, whose first real step is `gh issue view … --jq '<claimGate>'`; the gate errors unless the issue is `ready-for-agent` **and** unassigned (Factory `src/run-plan.ts` 131). After turn 1 the hook itself removed `ready-for-agent` and assigned the agent (`work.ts` hook). A resume `run()` with the same hooks therefore fails. `createSandbox` sidesteps it (hooks once); a cold-fallback `run()` needs a hook set without the gate.
- **Session id is not surfaced.** `work.ts` `await deps.run(...)` discards `RunResult`; the id lives only in the stream's init line / `iterations[].sessionId`. The worker contract in the base doc (§5, final `{"type":"result", ...RunResult}` line) would carry it; the orchestrator must store it per Task.
- **Prompt for follow-ups.** `resume()` sends the inline prompt as-is (`promptArgs` dropped, no expansion). The `<promise>COMPLETE</promise>` completion signal and 600 s idle timeout still apply per turn.
- **Docker stop delay** is fixable in the image (`exec` a signal-aware init, or `docker run --init` / a `STOPSIGNAL SIGKILL`); SC's `runFlags` would need the flag, so the Dockerfile is the reachable lever. Not tried.

## Unverified

- End-to-end turn latency for a real factory run (cold or warm); only `docker run`/`stop` were timed, on a stock image.
- Claude Code start-up time inside the sandbox.
- Whether gitignored files survive the clean-worktree removal (§3).
- Behaviour of `--input-format stream-json` with Sandcastle's 0.19 `extraArgs` (reasoned from the closed stdin, not run).
- SC 0.19.0 was spot-checked for the stdin close, `extraArgs` and `sleep infinity` only; the rest of this doc is 0.14.1.
