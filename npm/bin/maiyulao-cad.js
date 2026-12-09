#!/usr/bin/env node
"use strict";

const { spawnSync } = require("child_process");
const fs = require("fs");
const path = require("path");

function resolveBinary() {
  const isWin = process.platform === "win32";
  const binName = isWin ? "maiyulao-cad.exe" : "maiyulao-cad";
  const vendored = path.join(__dirname, "..", "vendor", binName);
  if (fs.existsSync(vendored)) {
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
  if (fs.existsSync(localDev)) {
    return localDev;
  }
  // Fallback to PATH
  return isWin ? "maiyulao-cad.exe" : "maiyulao-cad";
}

const bin = resolveBinary();
const res = spawnSync(bin, process.argv.slice(2), { stdio: "inherit" });

if (res.error) {
  if (res.error.code === "ENOENT") {
    console.error(
      "[maiyulao-cad] Native binary not found. Run `npm rebuild maiyulao-cad` or download from:\n" +
        "  https://github.com/daugf2527/maiyulao-cad/releases"
    );
  } else {
    console.error(`[maiyulao-cad] Failed to launch ${bin}: ${res.error.message}`);
  }
  process.exit(1);
}

process.exit(res.status === null ? 1 : res.status);
