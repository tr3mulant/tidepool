# tidepool

A multi-project agent orchestrator: a chat message becomes work that a sandboxed agent carries out.

## Language

**Target Repo**:
A GitHub repo, named `owner/repo`, that tidepool runs a Worker against. Same meaning as in sandcastle-factory.
_Avoid_: project, target, client repo

**Task**:
One unit of work that starts from a chat message, tracked from creation to an outcome by its status.
_Avoid_: job, run, ticket

**Worker**:
The sandboxed agent process that carries out one Task.
_Avoid_: agent, runner, box

**Event**:
One record a Worker reports about its progress while it runs, kept so the Task's log can be replayed.
_Avoid_: message, log line
