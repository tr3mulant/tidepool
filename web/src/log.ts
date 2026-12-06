/** An Event as the daemon sends it: `{seq, ts, type, …payload}`. */
export interface LogEvent {
  seq: number;
  ts: string;
  type: string;
  [field: string]: unknown;
}

/**
 * The log's lines: a `text` Event is a chunk of the Captain's prose, not a whole line, so a run of
 * consecutive `text` Events is joined into one line carrying the first chunk's seq and ts.
 * The factory's `version` Event is protocol plumbing, not a line.
 */
export function lines(events: LogEvent[]): LogEvent[] {
  const out: LogEvent[] = [];
  for (const e of events) {
    const last = out.at(-1);
    if (e.type === "version") continue;
    if (e.type === "text" && last?.type === "text") {
      out[out.length - 1] = { ...last, text: String(last.text) + String(e.text) };
    } else {
      out.push(e);
    }
  }
  return out;
}
