"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { Writable } = require("node:stream");
const { test, after } = require("node:test");

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "cad-node-"));
after(() => fs.rmSync(dir, { recursive: true, force: true }));
fs.copyFileSync(path.join(__dirname, "../npm/index.js"), path.join(dir, "index.js"));
fs.mkdirSync(path.join(dir, "vendor"));
const binary = path.join(dir, "vendor/maiyulao-cad");
fs.writeFileSync(binary, `#!/usr/bin/env node
const write = require("fs").writeSync;
const arg = process.argv[2];
if (arg === "wait") setTimeout(() => {}, 6000);
else if (arg === "fail") { write(2, "bad input"); process.exitCode = 2; }
else if (arg === "short") write(1, '{"ok":');
else if (arg === "out") write(1, "x".repeat(400000));
else if (arg === "err") write(2, "y".repeat(400000));
else if (arg === "both") {
  write(2, "y".repeat(400000));
  write(1, "x".repeat(400000));
} else write(1, JSON.stringify(process.argv.slice(2)));
`, { mode: 0o755 });
process.env.CADPEEK_NODE_CONCURRENCY = "2";
const cad = require(path.join(dir, "index.js"));

test("sync API and async JSON preserve CLI arguments and reject truncated output", async () => {
  const file = "drawing with spaces.dxf";
  const args = ["inspect", file, "--json", "--full"];
  assert.deepEqual(await cad.inspectAsync(file, ["--full"]), args);
  assert.deepEqual(JSON.parse(cad.run(args, { stdio: ["ignore", "pipe", "pipe"] })), args);
  await assert.rejects(cad.runJsonAsync(["short"]), SyntaxError);
  await assert.rejects(cad.runJsonAsync(["fail"]), { code: 2, stderr: "bad input" });
});

test("drain both pipes, enforce per-stream limits and support backpressure", async () => {
  assert.equal((await cad.runAsync(["both"])).length, 400000);
  for (const which of ["out", "err"]) {
    await assert.rejects(cad.runAsync([which], { maxBuffer: 1024 }), {
      code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER",
    });
  }
  let count = 0;
  const stdout = new Writable({
    highWaterMark: 1,
    write(chunk, enc, done) {
      count += chunk.length;
      setImmediate(done);
    },
  });
  assert.equal(await cad.runAsync(["out"], { stdout, maxBuffer: 1024 }), undefined);
  assert.equal(count, 400000);
  assert.equal(stdout.writableFinished, true);
  const bad = new Writable({ write(chunk, enc, done) { done(new Error("disk full")); } });
  await assert.rejects(cad.runAsync(["out"], { stdout: bad }), /disk full/);
});

test("saturation, cancellation and slot release", async () => {
  const controller = new AbortController();
  const first = cad.runAsync(["wait"], { signal: controller.signal });
  const second = cad.runAsync(["wait"], { signal: controller.signal });
  await assert.rejects(cad.runAsync(["wait"]), { code: "CADPEEK_BUSY" });
  controller.abort();
  await Promise.all([first, second].map(p => assert.rejects(p, { name: "AbortError" })));
  await assert.rejects(cad.runAsync(["wait"], { signal: controller.signal }), { name: "AbortError" });
  await Promise.all([cad.runJsonAsync(["ok"]), cad.runJsonAsync(["ok"])]);
});

test("spawn error releases the slot", async () => {
  await assert.rejects(cad.runAsync([], { cwd: path.join(dir, "missing") }), { code: "ENOENT" });
  await Promise.all([cad.runAsync([]), cad.runAsync([])]);
});

test("abort also cancels an output stream stalled after child exit", { timeout: 3000 }, async () => {
  const controller = new AbortController();
  const stdout = new Writable({
    write(chunk, enc, done) { done(); },
    final() {
      // The child's stdout is closed. Simulate a destination blocked in finalization.
      setTimeout(() => controller.abort(), 100);
    },
  });
  await assert.rejects(cad.runAsync(["ok"], { stdout, signal: controller.signal }), {
    name: "AbortError",
  });
  assert.equal(stdout.destroyed, true);
  await Promise.all([cad.runAsync([]), cad.runAsync([])]);
});
