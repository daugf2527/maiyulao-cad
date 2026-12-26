#!/usr/bin/env node
"use strict";

const { spawnSync } = require("child_process");
const os = require("os");
const path = require("path");
const { resolveBinary } = require("../scripts/resolve-binary");

const INSTALL_HELP =
  "[maiyulao-cad] Native binary not found. Run `npm rebuild maiyulao-cad`, set MAIYULAO_CAD_BINARY_PATH, or download from:\n" +
  "  https://github.com/daugf2527/maiyulao-cad/releases";

if (process.env.MAIYULAO_CAD_WRAPPER_ACTIVE === "1") {
  console.error(
    "[maiyulao-cad] Detected recursive npm wrapper invocation while native binary is missing.\n" +
      INSTALL_HELP
  );
  process.exit(1);
}

// Keep the canonical filename here so package-manager copies can be recognized too.
const { binary: bin, invalidOverride } = resolveBinary(process.env, [
  path.join(__dirname, "maiyulao-cad.js"), __filename, process.argv[1],
]);
if (invalidOverride) {
  console.error(
    `[maiyulao-cad] MAIYULAO_CAD_BINARY_PATH is invalid or points to the JS wrapper: ${invalidOverride}\n` +
      INSTALL_HELP
  );
  process.exit(1);
}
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
