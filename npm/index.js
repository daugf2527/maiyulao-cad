"use strict";

const { execFileSync, spawn } = require("child_process");
const { resolveBinary } = require("./scripts/resolve-binary");
const path = require("path");
const { Readable, Writable } = require("stream");
const { pipeline } = require("stream/promises");

const maxBuffer = 64 * 1024 * 1024;
const DEFAULT_CONCURRENCY = 2;
function parseConcurrency(raw) {
  if (raw === undefined || raw === null) return DEFAULT_CONCURRENCY;
  const text = String(raw).trim();
  if (text === "") return DEFAULT_CONCURRENCY;
  const value = Number(text);
  return Number.isSafeInteger(value) && value >= 1 ? value : NaN;
}
const concurrency = parseConcurrency(process.env.CADPEEK_NODE_CONCURRENCY);
let running = 0;

function getBinaryPath(env = process.env) {
  const { binary, invalidOverride } = resolveBinary(env, [
    __filename, path.join(__dirname, "bin", "maiyulao-cad.js"),
  ]);
  if (binary) return binary;
  const message = invalidOverride
    ? `[maiyulao-cad] Invalid MAIYULAO_CAD_BINARY_PATH: ${invalidOverride}`
    : "[maiyulao-cad] Native binary not found. Run `npm rebuild maiyulao-cad`, set MAIYULAO_CAD_BINARY_PATH, or download from https://github.com/daugf2527/maiyulao-cad/releases";
  throw Object.assign(new Error(message), { code: "ENOENT" });
}

function run(args, opts = {}) {
  return execFileSync(getBinaryPath(opts.env || process.env), args, {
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
  const { cwd, env, signal, input, stdout, maxBuffer: limit = maxBuffer } = opts;
  if (!Number.isSafeInteger(limit) || limit < 1) throw new RangeError("Invalid maxBuffer");
  if (input !== undefined && typeof input !== "string" && !Buffer.isBuffer(input)) {
    throw new TypeError("input must be a string or Buffer");
  }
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
    let child;
    try {
      child = spawn(getBinaryPath(env || process.env), args, {
        cwd, env, windowsHide: true, stdio: [input === undefined ? "ignore" : "pipe", "pipe", "pipe"],
        signal, killSignal: "SIGKILL",
      });
    } catch (error) {
      if (stdout) {
        // No child pipe exists yet, but the admitted job owns this destination.
        const failedStartup = new Readable({
          read() {
            this.destroy(error);
          },
        });
        await pipeline(failedStartup, stdout).catch(() => {});
      }
      throw error;
    }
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
    let inputError;
    const sent = child.stdin && pipeline(Readable.from([input]), child.stdin, { signal: streams.signal })
      .catch((error) => {
        // The CLI may reject its arguments before reading stdin. Preserve its exit diagnostics.
        if (error.code === "EPIPE" || error.code === "ERR_STREAM_PREMATURE_CLOSE") inputError = error;
        else fail(error);
      });
    const [{ code, killedBy }] = await Promise.all([
      closed,
      pipeline(child.stdout, stdout || out.stream, { signal: streams.signal }).catch(fail),
      pipeline(child.stderr, err.stream, { signal: streams.signal }).catch(fail),
      sent,
    ]);
    if (failure) throw failure;
    if (code !== 0) {
      throw Object.assign(new Error(`CAD process exited with ${killedBy || code}`), {
        code, signal: killedBy, stderr: err.text(), stdout: out?.text(),
      });
    }
    if (inputError) throw inputError;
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

// A relative filename such as "-draft.dxf" must reach the CLI as a path.
function drawingPathArg(filename) {
  return typeof filename === "string" && filename.length > 1 && filename.startsWith("-")
    ? `.${path.sep}${filename}`
    : filename;
}

function inspectAsync(file, extraArgs = [], opts = {}) {
  return runJsonAsync(["inspect", drawingPathArg(file), "--json", ...extraArgs], opts);
}

function inspect(file, extraArgs = []) {
  return JSON.parse(run(["inspect", drawingPathArg(file), "--json", ...extraArgs]));
}

function search(file, pattern, extraArgs = []) {
  // Stay on the hidden `search` verb until `query --text` reaches parity: `query` returns scene-entity
  // rows (no source/x/y/suggested_bbox), skips table cells and design notes, and defaults to
  // --limit 200 instead of 100. Migrating would silently change the SDK's search() result shape.
  // Search strings such as "-A" are CAD label text, not CLI options, hence the `--` separator.
  return JSON.parse(run(["search", "--json", ...extraArgs, drawingPathArg(file), "--", pattern]));
}

function crop(file, outputPath, extraArgs = []) {
  return run(["render", drawingPathArg(file), "-o", drawingPathArg(outputPath), ...extraArgs]);
}

function exportPdf(file, outputPath, extraArgs = []) {
  const splitFrames = extraArgs.includes("--split-frames");
  // `render` routes on the output extension: only `.pdf` yields a PDF and every other name falls back
  // to a raster image. exportPdf() promises a PDF, so non-.pdf single-file outputs keep the `pdf` verb.
  if (!splitFrames && path.extname(String(outputPath)).toLowerCase() !== ".pdf") {
    return run(["pdf", drawingPathArg(file), "-o", drawingPathArg(outputPath), ...extraArgs]);
  }
  const args = ["render", drawingPathArg(file), "-o", drawingPathArg(outputPath)];
  if (splitFrames && !extraArgs.some(a => a === "--format" || a.startsWith("--format="))) {
    args.push("--format", "pdf");
  }
  return run([...args, ...extraArgs]);
}

function audit(file, extraArgs = []) {
  return JSON.parse(run(["audit", drawingPathArg(file), "--json", ...extraArgs]));
}

function stats(file, extraArgs = []) {
  return JSON.parse(run(["measure", drawingPathArg(file), "--json", ...extraArgs]));
}

function diff(oldFile, newFile, extraArgs = []) {
  return JSON.parse(run(["diff", drawingPathArg(oldFile), drawingPathArg(newFile), "--json", ...extraArgs]));
}

function annotate(file, outputPath, extraArgs = []) {
  return JSON.parse(run(["annotate", drawingPathArg(file), "-o", drawingPathArg(outputPath), "--json", ...extraArgs]));
}

function query(file, extraArgs = []) {
  return JSON.parse(run(["query", drawingPathArg(file), "--json", ...extraArgs]));
}

function measure(file, extraArgs = []) {
  return JSON.parse(run(["measure", drawingPathArg(file), "--json", ...extraArgs]));
}

function render(file, outputPath, extraArgs = []) {
  return run(["render", drawingPathArg(file), "-o", drawingPathArg(outputPath), ...extraArgs]);
}

function dts(opts = {}) {
  return run(["eval", "--dts"], opts);
}

function evalCad(code, extraArgs = [], opts = {}) {
  return JSON.parse(run(["eval", "--code", code, "--json", ...extraArgs], opts));
}

function evalCadAsync(code, extraArgs = [], opts = {}) {
  return runJsonAsync(["eval", "--code", code, "--json", ...extraArgs], opts);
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
  query,
  measure,
  render,
  annotate,
  crop,
  exportPdf,
  audit,
  stats,
  diff,
  dts,
  evalCad,
  evalCadAsync,
  doctor,
};
