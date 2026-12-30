// node --test collector/

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { check } from "./check.js";
import worker from "./worker.js";

// The program has a test that writes the same ones.
const examples = () => JSON.parse(readFileSync(new URL("examples.json", import.meta.url), "utf8").replaceAll("VERSION", "0.2.0"));

test("what the program sends is accepted", () => {
  assert.deepEqual(examples().map(check), ["use", "speed"]);
});

test("anything more, less or different is refused", () => {
  const change = (i, f) => { const e = examples()[i]; f(e); return check(e); };
  for (const [what, i, f] of [
    ["one more field", 0, (e) => (e.user = "Mario")],
    ["one more field inside", 0, (e) => (e.drives[0].serial = "Z9A")],
    ["a missing field", 1, (e) => delete e.cpu],
    ["a path as an error", 0, (e) => (e.errors = ["C:\\Users\\Mario\\a.rs:1"])],
    ["too many drives", 0, (e) => (e.drives = Array(17).fill(e.drives[0]))],
    ["a long text", 1, (e) => (e.game = "x".repeat(81))],
    ["markup out of the way", 1, (e) => (e.game = "caffè\n")],
    ["a negative number", 1, (e) => (e.alone = -1)],
    ["a number too precise", 1, (e) => (e.alone = 26.8123)],
    ["not a number", 1, (e) => (e.alone = "26.8")],
    ["another kind", 0, (e) => (e.kind = "toString")],
  ]) assert.equal(change(i, f), undefined, what);
  for (const r of [null, 1, "use", [], {}]) assert.equal(check(r), undefined);
});

test("the worker keeps only the report", async () => {
  const kept = [];
  const env = {
    LIMIT: { limit: async () => ({ success: true }) },
    DB: { prepare: (sql) => ({ bind: (...v) => ({ run: async () => kept.push([sql, ...v]) }) }) },
  };
  const send = async (body, options = {}) =>
    (await worker.fetch(new Request("https://x/report", { method: "POST", body, headers: { "cf-connecting-ip": "203.0.113.7", "content-length": String(body?.length ?? 0) }, ...options }), env)).status;
  const good = JSON.stringify(examples()[0]);
  assert.equal(await send(good), 204);
  assert.equal(kept.length, 1);
  assert.deepEqual(kept[0].slice(1), ["use", good]);
  assert.ok(!JSON.stringify(kept).includes("203.0.113"));
  assert.equal(await send("{"), 400);
  assert.equal(await send(" ".repeat(9000)), 413);
  assert.equal(await send(undefined, { method: "GET", body: undefined }), 405);
  env.LIMIT.limit = async () => ({ success: false });
  assert.equal(await send(good), 429);
  assert.equal(kept.length, 1);
});
