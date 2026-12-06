// Run: npm test (node's own runner; node strips the types).
import { test } from "node:test";
import assert from "node:assert/strict";
import { lines } from "./log.ts";

const ev = (seq: number, type: string, rest: object = {}) => ({ seq, ts: `t${seq}`, type, ...rest });

test("consecutive text chunks become one line stamped with the first chunk", () => {
  const out = lines([
    ev(1, "text", { text: "Reading the " }),
    ev(2, "text", { text: "issue.\n" }),
    ev(3, "toolCall", { name: "Bash", args: "ls" }),
    ev(4, "text", { text: "Done." }),
  ]);
  assert.deepEqual(out, [
    { seq: 1, ts: "t1", type: "text", text: "Reading the issue.\n" },
    { seq: 3, ts: "t3", type: "toolCall", name: "Bash", args: "ls" },
    { seq: 4, ts: "t4", type: "text", text: "Done." },
  ]);
});

test("the factory's version line is stored but not shown", () => {
  const out = lines([ev(1, "version", { protocol: 1 }), ev(2, "text", { text: "Hi" })]);
  assert.deepEqual(out, [{ seq: 2, ts: "t2", type: "text", text: "Hi" }]);
});

test("adding events never edits the lines already built from earlier ones", () => {
  const first = [ev(1, "text", { text: "a" })];
  const before = lines(first);
  lines([...first, ev(2, "text", { text: "b" })]);
  assert.deepEqual(before, [{ seq: 1, ts: "t1", type: "text", text: "a" }]);
});
