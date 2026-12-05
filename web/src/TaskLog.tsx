import { useEffect, useState } from "react";

/** An Event as the daemon sends it: `{seq, ts, type, …payload}`. */
export interface LogEvent {
  seq: number;
  ts: string;
  type: string;
  [field: string]: unknown;
}

/**
 * A Task's log from `GET /api/tasks/{id}/events`: the whole stored log, then live Events.
 * EventSource resends `Last-Event-ID` on reconnect, so a dropped connection resumes
 * without gaps or duplicates; `end` closes it for good.
 */
export function TaskLog({ id }: { id: number }) {
  const [events, setEvents] = useState<LogEvent[]>([]);

  useEffect(() => {
    setEvents([]);
    const es = new EventSource(`/api/tasks/${id}/events`);
    es.addEventListener("event", (e) => {
      const ev: LogEvent = JSON.parse(e.data);
      setEvents((cur) => [...cur, ev]);
    });
    es.addEventListener("end", () => es.close());
    return () => es.close();
  }, [id]);

  return (
    <pre className="log">
      {events.map(({ seq, ts, type, ...payload }) => (
        <div key={seq}>
          {ts} {type} {typeof payload.text === "string" ? payload.text : JSON.stringify(payload)}
        </div>
      ))}
    </pre>
  );
}
