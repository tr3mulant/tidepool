import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./theme.css";
import { SendBar } from "./SendBar";
import { useTasks } from "./tasks";

function App() {
  const { repos, tasks } = useTasks();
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
              </tr>
            </thead>
            <tbody>
              {tasks.map((t) => (
                <tr key={t.id} id={`task-${t.id}`}>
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
                </tr>
              ))}
            </tbody>
          </table>
        )}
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
