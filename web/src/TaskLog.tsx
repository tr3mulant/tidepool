import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { lines, type LogEvent } from "./log.ts";

/** Which filter checkbox a line falls under; markers (`claim`, `build`, `install`, `result`) are never filtered. */
type Kind = "output" | "prose" | "tool";
const KINDS: Kind[] = ["output", "prose", "tool"];
const MARKERS = ["claim", "build", "install", "result"];
const kind = (type: string): Kind => (type === "text" ? "prose" : type === "toolCall" ? "tool" : "output");

const time = (ts: string) => new Date(ts).toLocaleTimeString([], { hour12: false });
const str = (v: unknown) => (typeof v === "string" ? v : "");

/** A marker's text. */
function marker(e: LogEvent): ReactNode {
  switch (e.type) {
    case "claim":
      return e.claimed ? `claimed #${str(e.issue)}` : `#${str(e.issue)} not claimed: ${str(e.reason)}`;
    case "build": {
      const what = `${e.action === "pull" ? "pull" : "build"} ${str(e.image)}`;
      if (e.phase !== "failed") return `${what}: ${str(e.phase)}`;
      const hints = Array.isArray(e.hints) ? e.hints.map(String) : [];
      return [`${what}: failed. Full output: ${str(e.log)}`, str(e.output), ...hints].filter(Boolean).join("\n");
    }
    case "install":
      return e.ok ? "install ok" : "install failed, handed to the Captain";
    default: // result
      return (
        <>
          <b>{str(e.outcome).replace("_", " ")}</b>
          {e.reason ? ` — ${str(e.reason)}` : ""}
          {e.pr ? (
            <>
              {" — "}
              <a href={str(e.pr)} target="_blank" rel="noreferrer">
                {str(e.pr)}
              </a>
            </>
          ) : null}
          {e.resets ? `\nusage limit resets ${str(e.resets)}` : ""}
          {e.kept ? `\n${str(e.kept)}` : ""}
        </>
      );
  }
}

function Line({ e }: { e: LogEvent }) {
  const { seq: _seq, ts, type, ...payload } = e;
  const stamp = <span className="ts">{time(ts)}</span>;
  if (MARKERS.includes(type)) {
    const cls = type === "result" ? `ev ev-result status-${str(e.outcome)}` : "ev ev-marker";
    return (
      <div className={cls}>
        {stamp}
        {marker(e)}
      </div>
    );
  }
  let body: string;
  let cls = "ev ev-output";
  if (type === "text") [body, cls] = [str(e.text), "ev ev-text"];
  else if (type === "toolCall") [body, cls] = [`▸ ${str(e.name)} ${str(e.args)}`, "ev ev-toolCall"];
  else if (type === "log") body = str(e.text);
  else if (type === "message") {
    body = e.level && e.level !== "info" ? `${str(e.level)}: ${str(e.text)}` : str(e.text);
    cls += ` level-${str(e.level)}`;
  } else body = `${type} ${JSON.stringify(payload)}`; // unknown type: shown as is
  return (
    <div className={cls}>
      {stamp}
      {body}
    </div>
  );
}

/**
 * A Task's log from `GET /api/tasks/{id}/events`: the whole stored log, then live Events.
 * EventSource resends `Last-Event-ID` on reconnect, so a dropped connection resumes
 * without gaps or duplicates; `end` closes it for good. Mount with `key={id}`.
 */
export function TaskLog({ id }: { id: number }) {
  const [events, setEvents] = useState<LogEvent[]>([]);
  const [shown, setShown] = useState<Set<Kind>>(new Set(KINDS));
  const box = useRef<HTMLDivElement>(null);
  // Pinned to the bottom until the reader scrolls up.
  const pinned = useRef(true);

  useEffect(() => {
    const es = new EventSource(`/api/tasks/${id}/events`);
    es.addEventListener("event", (e) => {
      const ev: LogEvent = JSON.parse(e.data);
      setEvents((cur) => [...cur, ev]);
    });
    es.addEventListener("end", () => es.close());
    return () => es.close();
  }, [id]);

  const visible = lines(events).filter((e) => MARKERS.includes(e.type) || shown.has(kind(e.type)));

  useLayoutEffect(() => {
    const el = box.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  });

  function toggle(k: Kind) {
    setShown((cur) => {
      const next = new Set(cur);
      if (!next.delete(k)) next.add(k);
      return next;
    });
  }

  return (
    <>
      <div className="log-tools">
        {KINDS.map((k) => (
          <label key={k}>
            <input type="checkbox" checked={shown.has(k)} onChange={() => toggle(k)} /> {k}
          </label>
        ))}
      </div>
      <div
        className="log"
        ref={box}
        onScroll={(e) => {
          const el = e.currentTarget;
          pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
        }}
      >
        {visible.map((e) => (
          <Line key={e.seq} e={e} />
        ))}
      </div>
    </>
  );
}
