"use strict";

const { execFileSync, spawn } = require("child_process");
const fs = require("fs");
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

function safeRealpath(target) {
  if (!target) return null;
  try {
    return fs.realpathSync(target);
  } catch (_err) {
    return null;
  }
}

function safeStat(target) {
  if (!target) return null;
  try {
    return fs.statSync(target);
  } catch (_err) {
    return null;
  }
}

function normPath(p) {
  return process.platform === "win32" ? p.toLowerCase() : p;
}

function isExecutableFile(candidate) {
  const st = safeStat(candidate);
  if (!st || !st.isFile()) return false;
  if (process.platform !== "win32") {
    try {
      fs.accessSync(candidate, fs.constants.X_OK);
    } catch (_err) {
      return false;
    }
  }
  return true;
}

function isWrapperCandidate(candidate) {
  const rp = safeRealpath(candidate);
  if (!rp) return true;
  const nrp = normPath(rp);
  if (/\.(c?m?js|cmd|bat|ps1)$/i.test(rp)) return true;

  const selfIndex = safeRealpath(__filename);
  const selfBinDir = safeRealpath(path.join(__dirname, "bin"));
  const selfWrapper = safeRealpath(path.join(__dirname, "bin", "maiyulao-cad.js"));
  for (const excluded of [selfIndex, selfWrapper]) {
    if (excluded && nrp === normPath(excluded)) return true;
  }
  if (selfBinDir) {
    const prefix = normPath(selfBinDir) + path.sep;
    if (nrp === normPath(selfBinDir) || nrp.startsWith(prefix)) return true;
  }

  const st = safeStat(rp);
  if (!st || !st.isFile()) return true;
  if (selfWrapper) {
    const wst = safeStat(selfWrapper);
    if (wst && wst.ino && st.ino && wst.dev === st.dev && wst.ino === st.ino) return true;
  }
  if (st.size > 0 && st.size <= 32768) {
    let fd;
    try {
      fd = fs.openSync(rp, "r");
      const buf = Buffer.alloc(Math.min(st.size, 4096));
      const n = fs.readSync(fd, buf, 0, buf.length, 0);
      const slice = buf.subarray(0, n);
      const isElf = n >= 4 && slice[0] === 0x7f && slice[1] === 0x45 && slice[2] === 0x4c && slice[3] === 0x46;
      const isPe = n >= 2 && slice[0] === 0x4d && slice[1] === 0x5a;
      const magic = n >= 4 ? slice.readUInt32BE(0) : 0;
      const isMachO =
        magic === 0xfeedface ||
        magic === 0xcefaedfe ||
        magic === 0xfeedfacf ||
        magic === 0xcffaedfe ||
        magic === 0xcafebabe;
      if (!isElf && !isPe && !isMachO) {
        const text = slice.toString("utf8");
        if (text.includes("maiyulao-cad.js") || text.includes("npm/bin/maiyulao-cad")) {
          return true;
        }
      }
    } catch (_err) {
      return true;
    } finally {
      if (fd !== undefined) {
        try {
          fs.closeSync(fd);
        } catch (_err) {}
      }
    }
  }
  return false;
}

function getEnvironmentValue(env, name) {
  if (!env || process.platform !== "win32") return env?.[name];
  // Plain objects passed as opts.env do not behave like Windows process.env.
  // Match Node's Windows child environment order for case-duplicate keys.
  let first;
  for (const key in env) {
    if (key.toUpperCase() === name && (first === undefined || key < first)) first = key;
  }
  return first === undefined ? undefined : env[first];
}

function getBinaryPath(env = process.env) {
  const isWin = process.platform === "win32";
  const binName = isWin ? "maiyulao-cad.exe" : "maiyulao-cad";

  const explicit = (getEnvironmentValue(env, "MAIYULAO_CAD_BINARY_PATH") || "").trim();
  if (explicit) {
    if (isExecutableFile(explicit) && !isWrapperCandidate(explicit)) {
      return fs.realpathSync(explicit);
    }
    throw Object.assign(
      new Error(`[maiyulao-cad] Invalid MAIYULAO_CAD_BINARY_PATH: ${explicit}`),
      { code: "ENOENT" }
    );
  }

  const vendored = path.join(__dirname, "vendor", binName);
  if (isExecutableFile(vendored) && !isWrapperCandidate(vendored)) return vendored;

  const localDev = path.join(
    __dirname,
    "..",
    "rust",
    "cadpeek_rs",
    "target",
    "release",
    binName
  );
  if (
    getEnvironmentValue(env, "MAIYULAO_CAD_USE_LOCAL_DEV") === "1" &&
    isExecutableFile(localDev) &&
    !isWrapperCandidate(localDev)
  ) {
    return localDev;
  }

  const envPath = getEnvironmentValue(env, "PATH");
  const rawPath = (envPath === undefined ? process.env.PATH : envPath) || "";
  for (const entry of rawPath.split(path.delimiter)) {
    const dir = entry.trim();
    if (!dir) continue;
    const candidate = path.join(dir, binName);
    if (isExecutableFile(candidate) && !isWrapperCandidate(candidate)) {
      return fs.realpathSync(candidate);
    }
  }

  if (isExecutableFile(localDev) && !isWrapperCandidate(localDev)) return localDev;

  throw Object.assign(
    new Error(
      "[maiyulao-cad] Native binary not found. Run `npm rebuild maiyulao-cad`, set MAIYULAO_CAD_BINARY_PATH, or download from https://github.com/daugf2527/maiyulao-cad/releases"
    ),
    { code: "ENOENT" }
  );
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
  // Search strings such as "-A" are CAD label text, not CLI options.
  return JSON.parse(run(["search", "--json", ...extraArgs, drawingPathArg(file), "--", pattern]));
}

function crop(file, outputPath, extraArgs = []) {
  return run(["crop", drawingPathArg(file), "-o", drawingPathArg(outputPath), ...extraArgs]);
}

function exportPdf(file, outputPath, extraArgs = []) {
  return run(["pdf", drawingPathArg(file), "-o", drawingPathArg(outputPath), ...extraArgs]);
}

function audit(file, extraArgs = []) {
  return JSON.parse(run(["audit", drawingPathArg(file), "--json", ...extraArgs]));
}

function stats(file, extraArgs = []) {
  return JSON.parse(run(["stats", drawingPathArg(file), "--json", ...extraArgs]));
}

function diff(oldFile, newFile, extraArgs = []) {
  return JSON.parse(run(["diff", drawingPathArg(oldFile), drawingPathArg(newFile), "--json", ...extraArgs]));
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
