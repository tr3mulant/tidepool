import { useEffect, useState, type KeyboardEvent } from "react";

/** Target Repo dropdown + message box. A send creates an issue and a Task. */
export function SendBar() {
  const [repos, setRepos] = useState<string[]>([]);
  const [repo, setRepo] = useState("");
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const [sending, setSending] = useState(false);

  useEffect(() => {
    fetch("/api/repos")
      .then((r) => r.json())
      .then((rs: string[]) => {
        setRepos(rs);
        setRepo((cur) => cur || rs[0] || "");
      })
      .catch((e) => setError(`loading repos: ${e}`));
  }, []);

  async function send() {
    if (sending) return;
    setSending(true);
    setError("");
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
          {error}
        </p>
      )}
    </div>
  );
}
