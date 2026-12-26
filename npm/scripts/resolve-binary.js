"use strict";

const fs = require("fs");
const path = require("path");
const npmDir = path.join(__dirname, "..");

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

function isNativeHeader(buf) {
  if (buf.length >= 4) {
    // ELF
    if (buf[0] === 0x7f && buf[1] === 0x45 && buf[2] === 0x4c && buf[3] === 0x46) return true;
    // Mach-O (32/64/universal)
    const magic = buf.readUInt32BE(0);
    if (
      magic === 0xfeedface ||
      magic === 0xcefaedfe ||
      magic === 0xfeedfacf ||
      magic === 0xcffaedfe ||
      magic === 0xcafebabe
    ) {
      return true;
    }
  }
  // Windows PE ("MZ")
  if (buf.length >= 2 && buf[0] === 0x4d && buf[1] === 0x5a) return true;
  return false;
}

function buildSelfMatcher(wrapperPaths) {
  const excludedPaths = new Set();
  const excludedInodes = [];
  for (const p of wrapperPaths) {
    const rp = safeRealpath(p);
    if (rp && !excludedPaths.has(normPath(rp))) {
      excludedPaths.add(normPath(rp));
      const st = safeStat(rp);
      if (st && st.ino) {
        excludedInodes.push({ dev: st.dev, ino: st.ino });
      }
    }
  }
  const ownBinDir = safeRealpath(path.join(npmDir, "bin"));
  const ownBinPrefix = ownBinDir ? normPath(ownBinDir) + path.sep : null;

  return function isSelfWrapper(candidate) {
    const rp = safeRealpath(candidate);
    if (!rp) return true;
    const nrp = normPath(rp);
    if (excludedPaths.has(nrp)) return true;
    if (ownBinDir && (nrp === normPath(ownBinDir) || nrp.startsWith(ownBinPrefix))) {
      return true;
    }
    if (/\.(c?m?js|cmd|bat|ps1)$/i.test(rp)) {
      return true;
    }
    const st = safeStat(rp);
    if (!st || !st.isFile()) return true;
    if (st.ino && excludedInodes.some((id) => id.dev === st.dev && id.ino === st.ino)) {
      return true;
    }
    // Reject package-manager shims (pnpm/yarn/Git-Bash) that wrap maiyulao-cad.js
    if (st.size > 0 && st.size <= 32768) {
      let fd;
      try {
        fd = fs.openSync(rp, "r");
        const buf = Buffer.alloc(Math.min(st.size, 4096));
        const bytesRead = fs.readSync(fd, buf, 0, buf.length, 0);
        const slice = buf.subarray(0, bytesRead);
        if (!isNativeHeader(slice)) {
          const head = slice.toString("utf8");
          if (head.includes("maiyulao-cad.js") || head.includes("npm/bin/maiyulao-cad")) {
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
  };
}

function getEnvironmentValue(env, name) {
  if (!env || env === process.env || process.platform !== "win32") return env?.[name];
  // Plain objects passed as opts.env do not behave like Windows process.env.
  // Match Node's Windows child environment order for case-duplicate keys.
  let first;
  for (const key in env) {
    if (key.toUpperCase() === name && (first === undefined || key < first)) first = key;
  }
  return first === undefined ? undefined : env[first];
}

// Resolve afresh for each SDK call. The CLI also excludes its actual invocation path.
function resolveBinary(env, wrapperPaths) {
  const isWrapper = buildSelfMatcher(wrapperPaths);
  const usable = candidate => isExecutableFile(candidate) && !isWrapper(candidate);
  const binName = process.platform === "win32" ? "maiyulao-cad.exe" : "maiyulao-cad";
  const explicit = (getEnvironmentValue(env, "MAIYULAO_CAD_BINARY_PATH") || "").trim();
  if (explicit) {
    return usable(explicit) ? { binary: fs.realpathSync(explicit) } : { invalidOverride: explicit };
  }

  const vendored = path.join(npmDir, "vendor", binName);
  if (usable(vendored)) return { binary: vendored };

  const localDev = path.join(npmDir, "..", "rust", "cadpeek_rs", "target", "release", binName);
  if (getEnvironmentValue(env, "MAIYULAO_CAD_USE_LOCAL_DEV") === "1" && usable(localDev)) {
    return { binary: localDev };
  }

  const envPath = getEnvironmentValue(env, "PATH");
  const rawPath = (envPath === undefined ? process.env.PATH : envPath) || "";
  for (const entry of rawPath.split(path.delimiter)) {
    const dir = entry.trim();
    if (!dir) continue;
    const candidate = path.join(dir, binName);
    if (usable(candidate)) return { binary: fs.realpathSync(candidate) };
  }
  return { binary: usable(localDev) ? localDev : null };
}

module.exports = { resolveBinary };
