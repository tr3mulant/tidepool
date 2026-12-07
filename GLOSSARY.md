# tidepool

A multi-project agent orchestrator: a chat message becomes work that a sandboxed agent carries out.

These terms are the one vocabulary for code, API, UI and docs alike.

## Language

**Target Repo**:
A GitHub repo, named `owner/repo`, that tidepool runs Captains against. Same meaning as in sandcastle-factory.
_Avoid_: project, target, client repo, harbor

**Task**:
One unit of work that starts from a chat message and is carried out by one Captain, tracked by its status until it ends: done, failed or canceled.
_Avoid_: job, run, ticket

**Turn**:
One stretch of a Captain's work on its Task, from a message to an outcome.
_Avoid_: run, iteration, round

**Event**:
One record a Captain reports about its progress while it runs, kept so the Task's log can be replayed.
_Avoid_: message, log line

**Hand-back**:
Giving a claimed issue back to the developer when its Task fails or is canceled: unassign it, swap `agent:working` for `ready-for-human`, and comment why. tidepool's Hand-back ends at `ready-for-human` (story 42), unlike sandcastle-factory's own, which ends at `ready-for-agent`.
_Avoid_: release, unclaim

**Harbor Log**:
The header every comment tidepool's own code posts on GitHub starts with, so readers can tell it from the developer's own words.
_Avoid_: signature (see **Signature**)

**Signature**:
The header every comment and PR body a Captain posts starts with: "⚓ Tidepool Captain at the helm". tidepool passes it to sandcastle-factory with `--signature`. Same meaning as in sandcastle-factory.
_Avoid_: footer, attribution, harbor log

**Frontend Protocol**:
sandcastle-factory's versioned contract for the programs that drive it, which tidepool is one of: how a Captain is started, the Events it writes to stdout (a `version` line first), and who does what, such as the Hand-back. tidepool follows the major it supports (v1) and rejects any other. Where a tidepool spec and the protocol disagree, the protocol wins. Same meaning as in sandcastle-factory.
_Avoid_: events API, wire format

### Roles

**Harbormaster**:
The long-lived LLM agent for one Target Repo that the user chats with, and that decides when to start a Captain.
_Avoid_: orchestrator, coordinator, admiral

**Captain**:
The sandboxed agent that carries out one Task, and that the user can talk to until that Task ends.
_Avoid_: worker, agent, runner, box, mariner

**Lookout**:
The background job that watches a Target Repo for new issues and reports them to its Harbormaster.
_Avoid_: intake, poller, tide
