import { useEffect, useState, type KeyboardEvent } from "react";
import type { Task } from "./tasks.ts";

/**
 * Target Repo dropdown + message box. A send creates an issue and a Task. The dropdown follows
 * `selected` (the repo in view) but can be changed before sending.
 */
export function SendBar({
  repos,
  selected,
  onSent,
}: {
  repos: string[];
  selected: string;
  onSent: (task: Task) => void;
}) {
  const [repo, setRepo] = useState("");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  // The running Task when the repo is busy (409), for the error's link.
  const [busyTask, setBusyTask] = useState<number | null>(null);
  const [sending, setSending] = useState(false);

  useEffect(() => setRepo(selected), [selected]);

  async function send() {
    if (sending) return;
    setSending(true);
    setError("");
    setBusyTask(null);
    try {
      const res = await fetch("/api/tasks", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ repo, message }),
      });
      if (res.ok) {
        setMessage("");
        onSent(await res.json());
      } else {
        const body = await res.json().catch(() => ({}));
        setError(body.error ?? `${res.status} ${res.statusText}`);
        if (typeof body.task === "number") setBusyTask(body.task);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      setSending(false);
    }
  }

  function onKeyDown(e: KeyboardEvent) {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      send();
    }
  }

  return (
    <div className="send-bar">
      <div className="composer">
        <textarea
          value={message}
          onChange={(e) => setMessage(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder="Title on the first line, then details"
          aria-label="Message"
          rows={3}
        />
        <div className="composer-actions">
          <select value={repo} onChange={(e) => setRepo(e.target.value)} aria-label="Target Repo">
            {repos.map((r) => (
              <option key={r}>{r}</option>
            ))}
          </select>
          <span className="hint">Ctrl+Enter to send</span>
          <button onClick={send} disabled={sending || !repo}>
            Send
          </button>
        </div>
      </div>
      {error && (
        <p className="error" role="alert">
          {busyTask === null ? (
            error
          ) : (
            <>
              {repo} is busy: <a href={`#task-${busyTask}`}>Task {busyTask}</a>
            </>
          )}
        </p>
      )}
    </div>
  );
}
