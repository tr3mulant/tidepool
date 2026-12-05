# Concurrent Tasks on one Target Repo

Question: [#15](https://github.com/tr3mulant/tidepool/issues/15). When tidepool runs two Captains (two `tsx src/main.ts <owner>/<repo> <issue> --events` processes) on the same Target Repo at once, which steps collide, and how does each fail?

Sources:
- sandcastle-factory `origin/main` at `00df845`: `src/work.ts`, `src/target.ts`, `src/run-plan.ts`.
- `@ai-hero/sandcastle` 0.14.1, the copy in sandcastle-factory's `node_modules`: `dist/chunk-EM4QNWKF.js` (worktrees) and `dist/chunk-WYOGXC72.js` (docker sandbox).
- Experiments in a scratch dir on this machine: git 2.43.0, Docker 29.10.1, buildx 0.39.1. They used a local bare repo as the remote and never touched a real remote. Each one runs both commands in parallel and repeats the race many times.

Shared state per Target Repo: the clone at `.repos/<owner>/<repo>` (`target.ts`), the Overrides folder `.overrides/<owner>__<repo>/` including its `.run/` subfolder and `packages` file (`run-plan.ts:106,116,121`), and the image tag `sandcastle:<owner>__<repo>` (`run-plan.ts:127`). The only per-Task state is the branch `agent/issue-<n>`, its worktree `.sandcastle/worktrees/agent-issue-<n>`, the Sandcastle log for that branch, and a container named `sandcastle-<uuid>`.

## Collision table

Rows are in run order. "Two different issues" is the normal case. The last two rows cover the same issue twice.

| Step (code) | Collides? | Failure mode | Evidence |
|---|---|---|---|
| First clone, when `.repos/<o>/<r>` is missing (`work.ts`: `if (!existsSync(clone)) git("clone", …)`) | Yes, but only on the very first run for the repo | Both processes pass `existsSync`. One `git clone` exits 128 with `destination path … already exists`, `could not create work tree dir … File exists`, or `cannot copy … hooks/…sample … File exists`. `execFileSync` throws, so that run fails before the claim. In all 10 trials the winner's clone passed fsck. | Verified locally, 10/10 rounds had exactly one loser. Unverified over HTTPS, where the loser's cleanup could act on a half-written dir. |
| `git fetch origin` on the shared clone (`work.ts`) | **Yes** | When both fetches update the same remote-tracking ref, one exits 1 with `error: cannot lock ref 'refs/remotes/origin/main': is at <new> but expected <old>`. `execFileSync` throws, so the run fails before the claim with no hand-back. The failure is a generic error (stack trace plus `result ok:false`), not a StopError. | Verified: 15/15 rounds, one of the two fetches failed every time. The window is the whole network fetch, so two Tasks starting together will likely hit it. |
| `.git/info/exclude` check-then-append (`work.ts`) | Harmless race | Both can append `.sandcastle/`, which duplicates the line and changes nothing. | Code reading. |
| `pruneBranches`: `for-each-ref` then `git branch -D` (`work.ts`) | No, in practice | It skips branches checked out in a worktree (`%(worktreepath)`), and both runs make the same delete decision from the same PR data, so B deletes only what A would delete itself. Concurrent `branch -D`, `branch -D` with `worktree add -b`, and `branch -D` with fetch all succeeded. A theoretical gap: B deletes A's existing `agent/issue-n` (closed PR, fully on it) between A's own prune and A's `worktree add`. A then hits `invalid reference` and falls back to `worktree add -b … origin/HEAD`, which is the same result A's own prune would have produced. | Verified 0/30 failures for 2× `branch -D` and for `branch -D` with `worktree add -b` (packed refs). Fallback: `addBranchWorktree` in `chunk-EM4QNWKF.js`. |
| `git worktree add` itself, two different branches (Sandcastle `create`, run with `-c branch.autoSetupMerge=false -c push.autoSetupRemote=false`) | No | Each add writes only its own `.git/worktrees/<id>` and its own branch ref. | Verified 0/30. Without Sandcastle's `-c` flags, `worktree add -b` writes upstream config and fails with `could not lock config file .git/config: File exists`. Sandcastle passes those flags (`NO_CONFIG_LOCK_FLAGS`). |
| Sandcastle `pruneStale` (runs before every `create`) while the other run's `worktree add` is in flight | **Yes** | `pruneStale` runs `git worktree prune` and then `rm -rf`s every dir under `.sandcastle/worktrees/` that `git worktree list` doesn't show. If it lands during the other run's `worktree add`, that add dies with `fatal: could not open '.git/worktrees/agent-…/gitdir' for writing: No such file or directory`. Sandcastle turns this into a `WorktreeError`, the run fails before the sandbox starts, and the issue is not claimed. A finished worktree is safe: it is registered, so it is never orphaned. | Verified: a bash copy of `pruneStale` looping against 300 sequential adds broke 12 adds (4%). Code: `pruneStale` in `chunk-EM4QNWKF.js`. The window is only the add itself, roughly tens of ms. |
| `.overrides/<tag>/.run/` is wiped with `rmSync` + `mkdirSync` at the start of every run and bind-mounted into the sandbox (`work.ts`: `rmSync(runDir…)`; `run-plan.ts:121`) | **Yes. Deterministic, not a race** | One folder per Target Repo, not per Task. When B starts at any point during A's run, which lasts minutes to hours, B deletes A's run dir and makes a new one at the same path. A's container keeps the deleted directory mounted, and creating files in it fails: `touch: /m/claimed: No such file or directory`. From then on, for A: (1) a Claim Gate that hasn't run yet fails at `touch sandbox-started`; (2) `add-package` records and `INSTALL_FAILED` writes fail; (3) A's host side reads B's markers. If A fails after it claimed but B has not claimed, A sees `claimed` missing and skips the hand-back, so A's issue stays `agent:working` with no comment. If B's gate refused, A reports `#A not claimed`. A merges B's `packages-added`, and loses its own. The `install` event reports B's result. | Verified with Docker: after the host `rm -rf` + `mkdir` of a bind-mounted dir, `touch` in the container failed and the host saw only the new dir's files. The marker logic is from code reading (`reportHooks` and the `.catch` in `work.ts`). |
| Package List merge in `finally` (read `packages`, write it back) (`work.ts`) | Yes, narrow | Lost update: both read the old list, and the last write drops the other run's additions. The window is microseconds, but the `.run/` row above already loses A's record. | Code reading. Unverified empirically. |
| Build log `.sandcastle/logs/build-sandcastle-<tag>.log`, opened with `"w"` (`work.ts` `build`) | Yes, cosmetic | Both truncate and write the same file, so the "last 100 lines" shown on a failed build can be the other run's output. | Code reading. |
| `docker build -t sandcastle:<tag>` (and `devcontainer build --image-name sandcastle-base:<tag>`) at the same time | No error; last writer wins | Both builds succeed. The tag ends up on whichever image finished last, and the other becomes dangling. If the inputs are identical, BuildKit gives both the same image ID, so nothing differs. If they differ (A's Package List grew, `--fresh`, Overrides edited, `CACHE_DATE` day rollover), A's `docker run` by tag name can start B's image. | Verified: different build-args gave two IDs and the tag held the second; identical inputs gave one ID with and without `--no-cache`. Sandcastle starts the container by `imageName` (`startContainer` in `chunk-WYOGXC72.js`). |
| Devcontainer scratch checkout (`GIT_INDEX_FILE=<tmp>` `checkout origin/HEAD -- .` into a `mkdtemp` dir) | No | Each run uses its own index and its own work tree. | Verified 0/20. |
| Container name | No | `sandcastle-${randomUUID()}`. | `chunk-WYOGXC72.js`. |
| Agent's git inside the sandbox | Possible, unverified | Sandcastle mounts the clone's whole `.git` into every sandbox (`resolveGitMounts`), so both agents write the same object store and refs. An agent's `git fetch` can hit the same `cannot lock ref` error as the host fetch. The agent sees a failed command, not a crashed run. Two `git push -u` at once can hit the `.git/config` lock. | Inferred from the fetch result above. Not tested inside containers. |
| Same issue twice: worktree | Yes | The second `create` finds the existing managed worktree for `agent/issue-n` and **reuses** it (`reuseCollidingWorktree`). B's Claim Gate then refuses (issue assigned), and B's release calls `cleanupWorktree`, which `git worktree remove --force`s the shared worktree whenever it has no uncommitted changes. That deletes A's live worktree under A's agent. | Code reading (`addOrReuseBranchWorktree`, `cleanupWorktree` in `chunk-EM4QNWKF.js`). Not run. |
| Same issue twice: Claim Gate | No; it catches the duplicate | The `gh issue view` check refuses the second run. | `work.ts` hooks. |

Not a collision: git's own `gc --auto` / `maintenance --auto` takes `gc.pid` as its lock (git docs, `git-gc`). That is unverified for this exact workload.

## What breaks, in short

- **Fails fast, before any claim** (the issue is untouched, rerunning works): concurrent fetch (likely), concurrent first clone, and `pruneStale` vs `worktree add` (rare).
- **Silent corruption of a run already in flight**: the shared `.overrides/<tag>/.run/`. Any second Task started while the first is running breaks the first one's claim markers, package record and hand-back. This is the only collision that can leave an issue stuck in `agent:working`.
- **Wrong image, no error**: same-tag builds when inputs differ.

## Options

Each option below lists what it costs. The decision is left open.

### Allow concurrency (no change in tidepool)

- Cost: everything in the table. The `.run/` wipe alone means a second Task on a busy Target Repo will very likely damage the first. The fetch race fails one run in roughly every pair started together.
- Making it safe needs changes in sandcastle-factory, not in tidepool:
  - `.run/` per Task, e.g. `.overrides/<tag>/.run/<issue>`, plus keeping it out of the build context.
  - Retry or lock around the fetch, the first clone and `pruneStale`/`create`. The `pruneStale` race is inside the Sandcastle package, so it needs an upstream change or a factory-side lock around `run()`'s startup.
  - Per-Task build log names.
  - Deciding the tag-swap question, e.g. tagging per Task or running by image ID.

  That is roughly 5 separate fixes, one of them in a dependency.

### Serialize per Target Repo (a queue or lock in tidepool, keyed by `owner/repo`)

- Cost: no throughput inside one Target Repo. A Task that takes hours blocks the next Task on that repo for hours. Target Repos still run in parallel with each other.
- No sandcastle-factory changes needed. Every collision above is per Target Repo, so different Target Repos share nothing except the Docker daemon and BuildKit cache, which handle concurrent builds.
- A slightly weaker variant only serializes startup, from clone/fetch through worktree creation. That still leaves the `.run/` wipe, which spans the whole run. So it is not enough without the factory fix.

### Refuse the second Task while one is running on that Target Repo

- Cost: the same safety as serializing and the same lack of throughput. The difference is that the user, or the Harbormaster, has to retry later instead of tidepool queueing it, so a Task can be dropped if nobody retries.
- It is simpler than a queue: one "is a Captain running for this repo" check.

### Same issue twice

This holds under every option. tidepool should never start two Tasks for one issue at once, because the Claim Gate stops the second run only after Sandcastle has already reused and can remove the first run's worktree. Serializing per Target Repo covers this automatically. Allowing concurrency would need its own per-issue guard.
