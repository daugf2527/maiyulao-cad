"use strict";

const { execFileSync } = require("child_process");
const fs = require("fs");
const path = require("path");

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
    maxBuffer: 64 * 1024 * 1024,
    ...opts,
  });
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
  inspect,
  search,
  crop,
  exportPdf,
  audit,
  stats,
  diff,
  doctor,
};
