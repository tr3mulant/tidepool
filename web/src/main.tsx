import { StrictMode, useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import "./theme.css";
import { SendBar } from "./SendBar";
import { useTasks, type Status, type Task } from "./tasks";
import { TaskLog } from "./TaskLog";

const STATUSES: Status[] = ["starting", "working", "pr_opened", "blocked", "failed", "cancelled"];
const live = (t: Task) => t.status === "starting" || t.status === "working";
const label = (s: string) => s.replace("_", " ");
const taskHref = (id: number) => `#task-${id}`;
const repoHref = (repo: string) => `#repo=${repo}`;

function ago(iso: string) {
  const s = Math.max(0, Math.round((Date.now() - Date.parse(iso)) / 1000));
  return s < 60 ? `${s}s` : s < 3600 ? `${Math.round(s / 60)}m` : s < 86400 ? `${Math.round(s / 3600)}h` : `${Math.round(s / 86400)}d`;
}

/** The selection lives in the URL hash (`#repo=owner/repo` or `#task-N`), so links and Back just work. */
function useHash() {
  const [hash, setHash] = useState(location.hash);
  useEffect(() => {
    const on = () => setHash(location.hash);
    addEventListener("hashchange", on);
    return () => removeEventListener("hashchange", on);
  }, []);
  return decodeURIComponent(hash);
}

function Badge({ status, text = label(status) }: { status: string; text?: string }) {
  return (
    <span className={`badge status-${status}`}>
      <span className="dot" />
      {text}
    </span>
  );
}

function Counts({ tasks }: { tasks: Task[] }) {
  return (
    <span className="counts">
      {STATUSES.map((s) => {
        const n = tasks.filter((t) => t.status === s).length;
        return n ? (
          <span key={s} className={`status-${s}`}>
            {n} {label(s)}
          </span>
        ) : null;
      })}
    </span>
  );
}

function TaskHeader({ task, cancelling, onCancel }: { task: Task; cancelling: boolean; onCancel: () => void }) {
  return (
    <>
      <b>
        #{task.issue} {task.title}
      </b>
      {live(task) && cancelling ? <Badge status="cancelled" text="cancelling" /> : <Badge status={task.status} />}
      <a href={task.issue_url} target="_blank" rel="noreferrer">
        {task.repo}#{task.issue}
      </a>
      {task.pr_url && (
        <a href={task.pr_url} target="_blank" rel="noreferrer">
          PR
        </a>
      )}
      {task.reason && <span className={`status-${task.status}`}>{task.reason}</span>}
      {live(task) && (
        <button onClick={onCancel} disabled={cancelling}>
          Cancel
        </button>
      )}
    </>
  );
}

function RepoTable({ tasks }: { tasks: Task[] }) {
  if (!tasks.length) return <p className="muted empty">No Tasks yet. Send a message below.</p>;
  return (
    <table className="tasks">
      <thead>
        <tr>
          <th>status</th>
          <th>issue</th>
          <th>title</th>
          <th>reason</th>
          <th>age</th>
        </tr>
      </thead>
      <tbody>
        {tasks.map((t) => (
          <tr key={t.id} onClick={() => (location.hash = taskHref(t.id))}>
            <td>
              <Badge status={t.status} />
            </td>
            <td>
              <a href={taskHref(t.id)}>#{t.issue}</a>
            </td>
            <td>{t.title}</td>
            <td className="muted">{t.reason}</td>
            <td className="muted">{ago(t.created_at)}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

function App() {
  const { repos, tasks } = useTasks();
  const hash = useHash();
  const [cancelling, setCancelling] = useState<Set<number>>(new Set());
  const [cancelError, setCancelError] = useState("");

  const taskId = /^#task-(\d+)$/.exec(hash)?.[1];
  const task = taskId === undefined ? undefined : tasks.find((t) => t.id === Number(taskId));
  const hashRepo = hash.startsWith("#repo=") ? hash.slice(6) : "";
  const repo = task?.repo ?? (repos.includes(hashRepo) ? hashRepo : repos[0] ?? "");

  useEffect(() => setCancelError(""), [taskId]);

  async function cancel(id: number) {
    setCancelError("");
    setCancelling((cur) => new Set(cur).add(id));
    try {
      const res = await fetch(`/api/tasks/${id}/cancel`, { method: "POST" });
      if (!res.ok) {
        const body = await res.json().catch(() => ({}));
        throw new Error(body.error ?? `${res.status} ${res.statusText}`);
      }
    } catch (e) {
      setCancelError(`cancel failed: ${e instanceof Error ? e.message : String(e)}`);
      setCancelling((cur) => {
        const next = new Set(cur);
        next.delete(id);
        return next;
      });
    }
  }

  const repoTasks = tasks.filter((t) => t.repo === repo);
  return (
    <div className="app">
      <aside>
        {repos.map((r) => (
          <div key={r}>
            <a className="repo" href={repoHref(r)} aria-current={!taskId && r === repo ? "page" : undefined}>
              {r}
            </a>
            {tasks
              .filter((t) => t.repo === r)
              .map((t) => (
                <a
                  key={t.id}
                  className="tab"
                  href={taskHref(t.id)}
                  aria-current={String(t.id) === taskId ? "page" : undefined}
                >
                  <span className={`dot status-${t.status}`} aria-label={label(t.status)} />
                  <span>
                    #{t.issue} {t.title}
                  </span>
                </a>
              ))}
          </div>
        ))}
      </aside>
      <main>
        <header>
          {taskId !== undefined ? (
            task && <TaskHeader task={task} cancelling={cancelling.has(task.id)} onCancel={() => cancel(task.id)} />
          ) : (
            <>
              <b>{repo}</b>
              <span className="muted">
                {repoTasks.filter(live).length} running · {repoTasks.length} Tasks
              </span>
            </>
          )}
          {cancelError && <span className="error">{cancelError}</span>}
          <Counts tasks={tasks} />
        </header>
        <div className="body">
          {taskId !== undefined ? <TaskLog key={taskId} id={Number(taskId)} /> : <RepoTable tasks={repoTasks} />}
        </div>
        <SendBar repos={repos} selected={repo} onSent={(t) => (location.hash = taskHref(t.id))} />
      </main>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
