#!/usr/bin/env node
"use strict";

const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

const INSTALL_HELP =
  "[maiyulao-cad] Native binary not found. Run `npm rebuild maiyulao-cad`, set MAIYULAO_CAD_BINARY_PATH, or download from:\n" +
  "  https://github.com/daugf2527/maiyulao-cad/releases";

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

function buildSelfMatcher() {
  const excludedPaths = new Set();
  const excludedInodes = [];
  for (const p of [__filename, process.argv[1]]) {
    const rp = safeRealpath(p);
    if (rp) {
      excludedPaths.add(normPath(rp));
      const st = safeStat(rp);
      if (st && st.ino) {
        excludedInodes.push({ dev: st.dev, ino: st.ino });
      }
    }
  }
  const ownBinDir = safeRealpath(__dirname);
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

function resolveBinary() {
  if (process.env.MAIYULAO_CAD_WRAPPER_ACTIVE === "1") {
    console.error(
      "[maiyulao-cad] Detected recursive npm wrapper invocation while native binary is missing.\n" +
        INSTALL_HELP
    );
    process.exit(1);
  }

  const isWin = process.platform === "win32";
  const binName = isWin ? "maiyulao-cad.exe" : "maiyulao-cad";
  const isSelfWrapper = buildSelfMatcher();

  const explicit = (process.env.MAIYULAO_CAD_BINARY_PATH || "").trim();
  if (explicit) {
    if (isExecutableFile(explicit) && !isSelfWrapper(explicit)) {
      return fs.realpathSync(explicit);
    }
    console.error(
      `[maiyulao-cad] MAIYULAO_CAD_BINARY_PATH is invalid or points to the JS wrapper: ${explicit}\n` +
        INSTALL_HELP
    );
    process.exit(1);
  }

  const vendored = path.join(__dirname, "..", "vendor", binName);
  if (isExecutableFile(vendored) && !isSelfWrapper(vendored)) {
    return vendored;
  }

  const localDev = path.join(
    __dirname,
    "..",
    "..",
    "rust",
    "cadpeek_rs",
    "target",
    "release",
    binName
  );
  if (
    process.env.MAIYULAO_CAD_USE_LOCAL_DEV === "1" &&
    isExecutableFile(localDev) &&
    !isSelfWrapper(localDev)
  ) {
    return localDev;
  }

  const pathEntries = (process.env.PATH || "").split(path.delimiter);
  for (const entry of pathEntries) {
    const dir = entry.trim();
    if (!dir) continue;
    const candidate = path.join(dir, binName);
    if (isExecutableFile(candidate) && !isSelfWrapper(candidate)) {
      return fs.realpathSync(candidate);
    }
  }

  if (isExecutableFile(localDev) && !isSelfWrapper(localDev)) {
    return localDev;
  }

  return null;
}

const bin = resolveBinary();
if (!bin) {
  console.error(INSTALL_HELP);
  process.exit(1);
}

const res = spawnSync(bin, process.argv.slice(2), {
  stdio: "inherit",
  env: { ...process.env, MAIYULAO_CAD_WRAPPER_ACTIVE: "1" },
});

if (res.error) {
  if (res.error.code === "ENOENT") {
    console.error(INSTALL_HELP);
  } else {
    console.error(`[maiyulao-cad] Failed to launch ${bin}: ${res.error.message}`);
  }
  process.exit(1);
}

// A supervisor can distinguish an interrupted CAD job from a CLI error. Re-raise
// every terminating signal the child reported rather than flattening it to 1.
if (process.platform !== "win32" && res.signal) {
  const signal = res.signal;
  const signalNumber = os.constants.signals && os.constants.signals[signal];
  process.exitCode = signalNumber ? 128 + signalNumber : 1;
  try {
    process.kill(process.pid, signal);
  } catch (_err) {
    process.exit(process.exitCode);
  }
} else {
  process.exit(res.status === null ? 1 : res.status);
}
