# tidepool

A multi-project agent orchestrator: a chat message becomes work that a sandboxed agent carries out.

These terms are the one vocabulary for code, API, UI and docs alike.

## Language

**Target Repo**:
A GitHub repo, named `owner/repo`, that tidepool runs Captains against. Same meaning as in sandcastle-factory.
_Avoid_: project, target, client repo, harbor

**Task**:
One unit of work that starts from a chat message and is carried out by one Captain, tracked by its status until it ends: done, failed or cancelled.
_Avoid_: job, run, ticket

**Turn**:
One stretch of a Captain's work on its Task, from a message to an outcome.
_Avoid_: run, iteration, round

**Event**:
One record a Captain reports about its progress while it runs, kept so the Task's log can be replayed.
_Avoid_: message, log line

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
