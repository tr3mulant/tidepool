# AGENTS.md

Instructions for any coding agent working in this repo.

- Keep it agent-agnostic. Don't commit tool-specific dirs (`.claude/`, `.cursor/`, `.codex/`, …).
- Work on a branch and open a PR. `main` is protected.
- Before opening a PR, run fmt, clippy, tests and typecheck (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck` in `web/`); CI enforces them.

## Agent skills

### Issue tracker

Issues live in GitHub Issues for `tr3mulant/tidepool` (via `gh`). See `docs/agents/issue-tracker.md`.

### Triage labels

Default vocabulary: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Branching

Branches are `feat/`, `fix/`, `docs/`, `research/` or `chore/`, with the issue number when there is one; worktrees live in `.agents/worktrees/`. See `docs/agents/branching.md`.
