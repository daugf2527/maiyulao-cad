"use strict";

const fs = require("fs");
const http = require("http");
const https = require("https");
const path = require("path");
const { execFileSync } = require("child_process");

const pkg = require("../../package.json");
const VERSION = pkg.version;
const REPO = "daugf2527/maiyulao-cad";

const TARGET_MAP = {
  "linux:x64": { target: "linux-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "linux:arm64": { target: "linux-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "android:arm64": { target: "android-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:arm64": { target: "darwin-arm64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:x64": { target: "darwin-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "win32:x64": { target: "windows-x86_64", ext: "zip", bin: "maiyulao-cad.exe" },
};

if (process.env.MAIYULAO_CAD_SKIP_DOWNLOAD === "1") {
  process.exit(0);
}

const key = `${process.platform}:${process.arch}`;
const spec = TARGET_MAP[key];
if (!spec) {
  console.warn(
    `[maiyulao-cad] No prebuilt binary for ${key}. You can build from source with:\n` +
      `  cargo install maiyulao-cad --no-default-features --features cli`
  );
  process.exit(0);
}

const vendorDir = path.join(__dirname, "..", "vendor");
const binDest = path.join(vendorDir, spec.bin);
if (fs.existsSync(binDest)) {
  process.exit(0);
}

const asset = `maiyulao-cad-v${VERSION}-${spec.target}.${spec.ext}`;
const defaultBase = `https://github.com/${REPO}/releases/download/v${VERSION}`;
const proxy = (process.env.GH_PROXY || "").replace(/\/+$/, "");
const downloadUrls = [];
if (process.env.MAIYULAO_CAD_DOWNLOAD_BASE) {
  downloadUrls.push(`${process.env.MAIYULAO_CAD_DOWNLOAD_BASE.replace(/\/+$/, "")}/${asset}`);
} else {
  if (proxy) {
    downloadUrls.push(`${proxy}/${defaultBase}/${asset}`);
  }
  downloadUrls.push(`${defaultBase}/${asset}`);
  if (!proxy) {
    downloadUrls.push(`https://gh-proxy.com/${defaultBase}/${asset}`);
    downloadUrls.push(`https://ghfast.top/${defaultBase}/${asset}`);
  }
}

function download(targetUrl, destPath, redirects = 0) {
  return new Promise((resolve, reject) => {
    if (redirects > 8) {
      return reject(new Error("Too many redirects"));
    }
    const client = targetUrl.startsWith("https:") ? https : http;
    const req = client.get(
      targetUrl,
      { headers: { "User-Agent": `maiyulao-cad-npm/${VERSION}` }, timeout: 30000 },
      (res) => {
        if (
          res.statusCode &&
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.resume();
          return resolve(download(res.headers.location, destPath, redirects + 1));
        }
        if (res.statusCode !== 200) {
          res.resume();
          return reject(new Error(`HTTP ${res.statusCode} fetching ${targetUrl}`));
        }
        const out = fs.createWriteStream(destPath);
        res.pipe(out);
        out.on("finish", () => out.close(resolve));
        out.on("error", reject);
      }
    );
    req.on("error", reject);
    req.on("timeout", () => {
      req.destroy(new Error("Request timed out"));
    });
  });
}

(async () => {
  fs.mkdirSync(vendorDir, { recursive: true });
  const archivePath = path.join(vendorDir, asset);
  try {
    console.log(`[maiyulao-cad] Downloading ${asset}...`);
    let lastErr = null;
    for (const candidate of downloadUrls) {
      try {
        await download(candidate, archivePath);
        lastErr = null;
        break;
      } catch (e) {
        lastErr = e;
        console.warn(`[maiyulao-cad] Download failed (${e.message}), trying next mirror...`);
      }
    }
    if (lastErr) {
      throw lastErr;
    }
    if (spec.ext === "tar.gz") {
      execFileSync("tar", ["-xzf", archivePath, "-C", vendorDir], { stdio: "inherit" });
    } else {
      execFileSync(
        "powershell",
        [
          "-NoProfile",
          "-Command",
          `Expand-Archive -Path '${archivePath}' -DestinationPath '${vendorDir}' -Force`,
        ],
        { stdio: "inherit" }
      );
    }
    fs.rmSync(archivePath, { force: true });
    if (process.platform !== "win32" && fs.existsSync(binDest)) {
      fs.chmodSync(binDest, 0o755);
    }
    console.log(`[maiyulao-cad] Installed native binary -> ${binDest}`);
  } catch (err) {
    fs.rmSync(archivePath, { force: true });
    console.warn(
      `[maiyulao-cad] Warning: could not download prebuilt binary (${err.message}).\n` +
        `  China mirror tip: GH_PROXY=https://gh-proxy.com npm rebuild maiyulao-cad\n` +
        `  Or install via Cargo: cargo install maiyulao-cad --no-default-features --features cli`
    );
  }
})();
