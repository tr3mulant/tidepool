import { useEffect, useState, type KeyboardEvent } from "react";

/** Target Repo dropdown + message box. A send creates an issue and a Task. */
export function SendBar({ repos }: { repos: string[] }) {
  const [repo, setRepo] = useState("");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  // The running Task when the repo is busy (409), for the error's link.
  const [busyTask, setBusyTask] = useState<number | null>(null);
  const [sending, setSending] = useState(false);

  useEffect(() => {
    setRepo((cur) => (repos.includes(cur) ? cur : repos[0] || ""));
  }, [repos]);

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
      <div className="send-row">
        <select value={repo} onChange={(e) => setRepo(e.target.value)} aria-label="Target Repo">
          {repos.map((r) => (
            <option key={r}>{r}</option>
          ))}
        </select>
        <textarea
          value={message}
          onChange={(e) => setMessage(e.target.value)}
          onKeyDown={onKeyDown}
          placeholder="Title on the first line, then details"
          aria-label="Message"
          rows={1}
        />
        <button onClick={send} disabled={sending || !repo}>
          Send
        </button>
      </div>
      {error && (
        <p className="error" role="alert">
          {busyTask === null ? (
            error
          ) : (
            // ponytail: links to the Task's row until the Task tabs exist.
            <>
              {repo} is busy: <a href={`#task-${busyTask}`}>Task {busyTask}</a>
            </>
          )}
        </p>
      )}
    </div>
  );
}
