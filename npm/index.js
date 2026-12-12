"use strict";

const { execFileSync, spawn } = require("child_process");
const fs = require("fs");
const path = require("path");
const { Writable } = require("stream");
const { pipeline } = require("stream/promises");

const maxBuffer = 64 * 1024 * 1024;
const concurrency = Number(process.env.CADPEEK_NODE_CONCURRENCY ?? 2);
let running = 0;

function getBinaryPath() {
  const isWin = process.platform === "win32";
  const binName = isWin ? "maiyulao-cad.exe" : "maiyulao-cad";
  const vendored = path.join(__dirname, "vendor", binName);
  if (fs.existsSync(vendored)) return vendored;
  const localDev = path.join(
    __dirname,
    "..",
    "rust",
    "cadpeek_rs",
    "target",
    "release",
    binName
  );
  if (fs.existsSync(localDev)) return localDev;
  return binName;
}

function run(args, opts = {}) {
  return execFileSync(getBinaryPath(), args, {
    encoding: "utf8",
    maxBuffer,
    ...opts,
  });
}

function capture(name, limit) {
  const chunks = [];
  let bytes = 0;
  return {
    stream: new Writable({
      write(chunk, encoding, done) {
        if (chunk.length > limit - bytes) {
          const error = new RangeError(`${name} exceeded maxBuffer`);
          error.code = "ERR_CHILD_PROCESS_STDIO_MAXBUFFER";
          return done(error);
        }
        bytes += chunk.length;
        chunks.push(chunk);
        done();
      },
    }),
    text: () => Buffer.concat(chunks, bytes).toString("utf8"),
  };
}

// No unbounded queue. A caller can await completion before submitting more work.
// A supplied stdout stream is owned and ended by pipeline, including on errors.
function abortError() {
  return Object.assign(new Error("The operation was aborted"), { name: "AbortError", code: "ABORT_ERR" });
}

async function runAsync(args, opts = {}) {
  if (!Number.isSafeInteger(concurrency) || concurrency < 1) {
    throw new RangeError("Invalid CADPEEK_NODE_CONCURRENCY");
  }
  const { cwd, env, signal, stdout, maxBuffer: limit = maxBuffer } = opts;
  if (!Number.isSafeInteger(limit) || limit < 1) throw new RangeError("Invalid maxBuffer");
  if (stdout !== undefined && !(stdout instanceof Writable)) {
    throw new TypeError("stdout must be a Writable stream");
  }
  if (signal?.aborted) throw abortError();
  if (running >= concurrency) {
    throw Object.assign(new Error("Too many concurrent CAD jobs"), { code: "CADPEEK_BUSY" });
  }
  running++;
  let abort;
  try {
    const out = stdout ? null : capture("stdout", limit);
    const err = capture("stderr", limit);
    const child = spawn(getBinaryPath(), args, {
      cwd, env, windowsHide: true, stdio: ["ignore", "pipe", "pipe"],
      signal, killSignal: "SIGKILL",
    });
    const streams = new AbortController();
    let failure;
    function fail(error) {
      if (failure) return;
      failure = error;
      streams.abort();
      if (child.pid && child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
    }
    // Error may precede close. Keep the slot until the child and both pipes finish.
    child.on("error", fail);
    // spawn stops watching the signal on child exit. Writable finalization can
    // still be waiting for the destination even when both pipes are closed.
    abort = () => fail(abortError());
    signal?.addEventListener("abort", abort, { once: true });
    const closed = new Promise((resolve) => {
      child.once("close", (code, killedBy) => resolve({ code, killedBy }));
    });
    const [{ code, killedBy }] = await Promise.all([
      closed,
      pipeline(child.stdout, stdout || out.stream, { signal: streams.signal }).catch(fail),
      pipeline(child.stderr, err.stream, { signal: streams.signal }).catch(fail),
    ]);
    if (failure) throw failure;
    if (code !== 0) {
      throw Object.assign(new Error(`CAD process exited with ${killedBy || code}`), {
        code, signal: killedBy, stderr: err.text(), stdout: out?.text(),
      });
    }
    return out?.text();
  } finally {
    if (abort) signal?.removeEventListener("abort", abort);
    running--;
  }
}

async function runJsonAsync(args, opts = {}) {
  if (opts.stdout !== undefined) throw new TypeError("Use runAsync for streamed stdout");
  return JSON.parse(await runAsync(args, opts));
}

function inspectAsync(file, extraArgs = [], opts = {}) {
  return runJsonAsync(["inspect", file, "--json", ...extraArgs], opts);
}

function inspect(file, extraArgs = []) {
  return JSON.parse(run(["inspect", file, "--json", ...extraArgs]));
}

function search(file, pattern, extraArgs = []) {
  return JSON.parse(run(["search", file, pattern, "--json", ...extraArgs]));
}

function crop(file, outputPath, extraArgs = []) {
  return run(["crop", file, "-o", outputPath, ...extraArgs]);
}

function exportPdf(file, outputPath, extraArgs = []) {
  return run(["pdf", file, "-o", outputPath, ...extraArgs]);
}

function audit(file, extraArgs = []) {
  return JSON.parse(run(["audit", file, "--json", ...extraArgs]));
}

function stats(file, extraArgs = []) {
  return JSON.parse(run(["stats", file, "--json", ...extraArgs]));
}

function diff(oldFile, newFile, extraArgs = []) {
  return JSON.parse(run(["diff", oldFile, newFile, "--json", ...extraArgs]));
}

function doctor() {
  return JSON.parse(run(["doctor", "--json"]));
}

module.exports = {
  getBinaryPath,
  run,
  runAsync,
  runJsonAsync,
  inspectAsync,
  inspect,
  search,
  crop,
  exportPdf,
  audit,
  stats,
  diff,
  doctor,
};
