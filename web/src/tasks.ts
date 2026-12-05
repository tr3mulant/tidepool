import { useEffect, useState } from "react";

export type Status = "starting" | "working" | "pr_opened" | "blocked" | "failed" | "cancelled";

export interface Task {
  id: number;
  repo: string;
  issue: number;
  issue_url: string;
  title: string;
  status: Status;
  reason?: string;
  pr_url?: string;
  created_at: string;
  updated_at: string;
}

export interface Live {
  repos: string[];
  /** Newest first. */
  tasks: Task[];
}

/**
 * Live view of `GET /api/tasks/stream`. Each (re)connect starts with a `snapshot`
 * that replaces everything; `task` frames upsert by id.
 */
export function useTasks(): Live {
  const [live, setLive] = useState<Live>({ repos: [], tasks: [] });

  useEffect(() => {
    const es = new EventSource("/api/tasks/stream");
    es.addEventListener("snapshot", (e) => {
      const s: Live = JSON.parse(e.data);
      setLive({ repos: s.repos, tasks: [...s.tasks].sort((a, b) => b.id - a.id) });
    });
    es.addEventListener("task", (e) => {
      const t: Task = JSON.parse(e.data);
      setLive((cur) => ({
        ...cur,
        tasks: [t, ...cur.tasks.filter((x) => x.id !== t.id)].sort((a, b) => b.id - a.id),
      }));
    });
    return () => es.close();
  }, []);

  return live;
}
