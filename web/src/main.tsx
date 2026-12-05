import { StrictMode, useState } from "react";
import { createRoot } from "react-dom/client";
import "./theme.css";
import { SendBar } from "./SendBar";
import { type Task, useTasks } from "./tasks";
import { TaskLog } from "./TaskLog";

/** Cancel on a live Task; shows "cancelling" until the status changes. */
function CancelButton({ task }: { task: Task }) {
  const [cancelling, setCancelling] = useState(false);
  if (task.status !== "starting" && task.status !== "working") return null;
  return (
    <button
      type="button"
      disabled={cancelling}
      onClick={async (e) => {
        e.stopPropagation();
        setCancelling(true);
        const res = await fetch(`/api/tasks/${task.id}/cancel`, { method: "POST" });
        if (!res.ok) setCancelling(false);
      }}
    >
      {cancelling ? "cancelling" : "Cancel"}
    </button>
  );
}

function App() {
  const { repos, tasks } = useTasks();
  const [selected, setSelected] = useState<number | null>(null);
  return (
    <>
      <main>
        <h1>tidepool</h1>
        {tasks.length === 0 ? (
          <p className="muted">No Tasks yet.</p>
        ) : (
          <table className="tasks">
            <thead>
              <tr>
                <th>status</th>
                <th>repo</th>
                <th>issue</th>
                <th>title</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {tasks.map((t) => (
                <tr
                  key={t.id}
                  id={`task-${t.id}`}
                  onClick={() => setSelected(t.id)}
                  aria-selected={selected === t.id}
                >
                  <td>
                    <span className={`badge status-${t.status}`}>{t.status}</span>
                  </td>
                  <td className="muted">{t.repo}</td>
                  <td>
                    <a href={t.issue_url} target="_blank" rel="noreferrer">
                      #{t.issue}
                    </a>
                  </td>
                  <td>{t.title}</td>
                  <td>
                    <CancelButton task={t} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        {selected !== null && <TaskLog id={selected} />}
      </main>
      <SendBar repos={repos} />
    </>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
