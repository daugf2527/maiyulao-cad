"use strict";

const crypto = require("crypto");
const fs = require("fs");
const https = require("https");
const path = require("path");
const { execFileSync } = require("child_process");

const pkg = require("../../package.json");
const VERSION = pkg.version;
const REPO = "daugf2527/maiyulao-cad";
const MAX_REDIRECTS = 10;

const TARGET_MAP = {
  "linux:x64": { target: "linux-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "linux:arm64": { target: "linux-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "android:arm64": { target: "android-aarch64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:arm64": { target: "darwin-arm64", ext: "tar.gz", bin: "maiyulao-cad" },
  "darwin:x64": { target: "darwin-x86_64", ext: "tar.gz", bin: "maiyulao-cad" },
  "win32:x64": { target: "windows-x86_64", ext: "zip", bin: "maiyulao-cad.exe" },
};

// Fallback pinned checksums for official releases when GitHub SHA256SUMS.txt cannot be reached directly
const BUILTIN_SHA256 = {
  "11.1.0": {
    "maiyulao-cad-v11.1.0-android-aarch64.tar.gz":
      "b3ea6805f78948dba4cc6c40c62db54a6e7310264083775cf6adc56c004a0e2d",
    "maiyulao-cad-v11.1.0-darwin-arm64.tar.gz":
      "c2cb77959af6886a3b1e0d1365da588e7352b4f611186140f3b553e1b10c2eb4",
    "maiyulao-cad-v11.1.0-darwin-x86_64.tar.gz":
      "08f180d3034bf6964c0472e98a64cb51ae7ba7cd392fd707670ee1729a1410fb",
    "maiyulao-cad-v11.1.0-linux-aarch64.tar.gz":
      "cf095a0e3fbe61b21ab35e0e1384e73b484828929c98c6851c1517584f80487f",
    "maiyulao-cad-v11.1.0-linux-x86_64.tar.gz":
      "2867796cc28535ae89ece9fbf975c475862318fc29f90cfaf91288dcfb49b77a",
    "maiyulao-cad-v11.1.0-windows-x86_64.zip":
      "93341e4f2582a1387fb5f956eb569a86cd48147c48cddc305a01250fabb799b9",
  },
  "11.0.0": {
    "maiyulao-cad-v11.0.0-android-aarch64.tar.gz":
      "866662aa06af781fe955644f60ed2365dea27a11338d50fc3d1590387552f20f",
    "maiyulao-cad-v11.0.0-darwin-arm64.tar.gz":
      "1bd8521f1d3a6844c96eb697a351ca37c7408346ae094e696c5ec720c129a6d0",
    "maiyulao-cad-v11.0.0-darwin-x86_64.tar.gz":
      "a8f135588f23b61328eb45a911b2f9580f1dcd2b21c3182871c653e49c093ee6",
    "maiyulao-cad-v11.0.0-linux-aarch64.tar.gz":
      "0f6331a0dc49430799b7b12baa0d51da6d50bdacae9cbcf43cf6704146707e1a",
    "maiyulao-cad-v11.0.0-linux-x86_64.tar.gz":
      "fd072a947acfe0b67a0ae2b59d2e7451dad71d99b9b119dda88d17e5594f84ed",
    "maiyulao-cad-v11.0.0-windows-x86_64.zip":
      "b1d0b8d096a6f429cddf8f2abd1bf904eef7b7cf5fe58363451d4f6da24fd947",
  },
  "10.0.0": {
    "maiyulao-cad-v10.0.0-android-aarch64.tar.gz":
      "e3c78bd2b06e663435a0c7fb0e71de0ffa3de89826da74852c88764a83ebc660",
    "maiyulao-cad-v10.0.0-darwin-arm64.tar.gz":
      "27818a793faabd08303aea69d6b9092287f630af20284d5664ec4a92b9edf458",
    "maiyulao-cad-v10.0.0-darwin-x86_64.tar.gz":
      "507dbca89badb061a1f56db407adb4e780cb5ca8605464416bee91e088bafb4f",
    "maiyulao-cad-v10.0.0-linux-aarch64.tar.gz":
      "5432a27931f2875d140984ad0ca9e0df26f1fa143ae68ac57e368f8b4db578b9",
    "maiyulao-cad-v10.0.0-linux-x86_64.tar.gz":
      "e74c7681962760e3b4344418d71ee81bade0e4f3211d122bbb4606f65253e474",
    "maiyulao-cad-v10.0.0-windows-x86_64.zip":
      "8b0bb3e43e72c0cb8c16513380a5a09be245aadc471206ea21eba430fe5022ea",
  },
  "8.0.2": {
    "maiyulao-cad-v8.0.2-android-aarch64.tar.gz":
      "3f5e0e6c3c0e4b758c29288aac3ff675a5265f80c951776656fd07c0d3ba8feb",
    "maiyulao-cad-v8.0.2-darwin-arm64.tar.gz":
      "8fc2b9ec07bc067d35519883dca3e6ef1dabe5ec2364c21b7954c35cd6666ebe",
    "maiyulao-cad-v8.0.2-darwin-x86_64.tar.gz":
      "1cd318e9f12f23c09f3030d55bf2b2b52b5289a8dea00110629a0112befaaea2",
    "maiyulao-cad-v8.0.2-linux-aarch64.tar.gz":
      "16ae457d4771563600e3357379fecf56e1bd351f27e5ea9b77c0f600e0a1df72",
    "maiyulao-cad-v8.0.2-linux-x86_64.tar.gz":
      "4b52723ffdcfbfa79938eb6a4aa1e22cd6b96c7cf114a067fdfa5f3d683e8b6f",
    "maiyulao-cad-v8.0.2-windows-x86_64.zip":
      "ddebfdcd01701b5cb07cc7a051654b96fe7e23905189c51233c1a5f9534694a5",
  },
  "8.0.1": {
    "maiyulao-cad-v8.0.1-android-aarch64.tar.gz":
      "c97da098f27fe98e71d82b106eaa107f5d8eb4478d2e418a979b1748899c283e",
    "maiyulao-cad-v8.0.1-darwin-arm64.tar.gz":
      "af93c4e7bbb8bfc3ecdc14f6d45c45e448d09a2150c26a66adf37cb9a3ba404f",
    "maiyulao-cad-v8.0.1-darwin-x86_64.tar.gz":
      "6ec185090d6236bfeb23edd782ad46b9b78b5a3c0099aec7367d800e736fd548",
    "maiyulao-cad-v8.0.1-linux-aarch64.tar.gz":
      "8f44a38acdcab036e414e0da042d695bfadde670a1293912a87338649959bc4a",
    "maiyulao-cad-v8.0.1-linux-x86_64.tar.gz":
      "324f88e6779ef6cf91d92f87cece763317077dc2eba55054042ab344e99d0de9",
    "maiyulao-cad-v8.0.1-windows-x86_64.zip":
      "37df9225236d2b7cf35c8563908822b1a999a0c6491f10defe1598df1f1fbbe2",
  },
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
const officialSumsUrl = `${defaultBase}/SHA256SUMS.txt`;
const proxy = (process.env.GH_PROXY || "").replace(/\/+$/, "");
const allowMirror = process.env.MAIYULAO_ALLOW_MIRROR === "1";
const skipVerify = process.env.MAIYULAO_SKIP_VERIFY === "1";

const downloadUrls = [];
if (process.env.MAIYULAO_CAD_DOWNLOAD_BASE) {
  downloadUrls.push(`${process.env.MAIYULAO_CAD_DOWNLOAD_BASE.replace(/\/+$/, "")}/${asset}`);
} else {
  if (proxy) {
    downloadUrls.push(`${proxy}/${defaultBase}/${asset}`);
  }
  downloadUrls.push(`${defaultBase}/${asset}`);
  if (allowMirror) {
    downloadUrls.push(`https://gh-proxy.com/${defaultBase}/${asset}`);
    downloadUrls.push(`https://ghfast.top/${defaultBase}/${asset}`);
  }
}

function httpsGet(targetUrl, redirects = 0, timeoutMs = 30000) {
  return new Promise((resolve, reject) => {
    if (redirects > MAX_REDIRECTS) {
      return reject(new Error("Too many redirects"));
    }
    let parsed;
    try {
      parsed = new URL(targetUrl);
    } catch (_err) {
      return reject(new Error(`Invalid URL: ${targetUrl}`));
    }
    if (parsed.protocol !== "https:") {
      return reject(new Error(`Refusing non-HTTPS URL: ${targetUrl}`));
    }

    const req = https.get(
      parsed,
      { headers: { "User-Agent": `maiyulao-cad-npm/${VERSION}` }, timeout: timeoutMs },
      (res) => {
        if (
          res.statusCode &&
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location
        ) {
          res.resume();
          let nextUrl;
          try {
            nextUrl = new URL(res.headers.location, parsed).toString();
          } catch (_err) {
            return reject(new Error(`Invalid redirect location: ${res.headers.location}`));
          }
          return resolve(httpsGet(nextUrl, redirects + 1, timeoutMs));
        }
        if (res.statusCode !== 200) {
          res.resume();
          return reject(new Error(`HTTP ${res.statusCode} fetching ${targetUrl}`));
        }
        resolve(res);
      }
    );
    req.on("error", reject);
    req.on("timeout", () => {
      req.destroy(new Error("Request timed out"));
    });
  });
}

async function download(targetUrl, destPath) {
  const res = await httpsGet(targetUrl);
  await new Promise((resolve, reject) => {
    const out = fs.createWriteStream(destPath);
    res.pipe(out);
    res.on("error", reject);
    out.on("finish", () => out.close(resolve));
    out.on("error", reject);
  });
}

async function fetchText(targetUrl, timeoutMs = 20000) {
  const res = await httpsGet(targetUrl, 0, timeoutMs);
  return new Promise((resolve, reject) => {
    const chunks = [];
    res.on("data", (chunk) => chunks.push(chunk));
    res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    res.on("error", reject);
  });
}

function parseSha256Sums(content, filename) {
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const match = trimmed.match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
    if (match && match[2].trim() === filename) {
      return match[1].toLowerCase();
    }
  }
  return null;
}

function fileSha256(filePath) {
  return new Promise((resolve, reject) => {
    const hash = crypto.createHash("sha256");
    const stream = fs.createReadStream(filePath);
    stream.on("data", (chunk) => hash.update(chunk));
    stream.on("end", () => resolve(hash.digest("hex").toLowerCase()));
    stream.on("error", reject);
  });
}

async function resolveExpectedSha256() {
  const builtin = BUILTIN_SHA256[VERSION] && BUILTIN_SHA256[VERSION][asset];
  if (builtin) {
    console.log(`[maiyulao-cad] Using built-in official SHA-256 checksum for v${VERSION}.`);
    return builtin;
  }

  let sumsText;
  try {
    sumsText = await fetchText(officialSumsUrl, 20000);
  } catch (err) {
    if (proxy) {
      const proxySumsUrl = `${proxy}/${officialSumsUrl}`;
      console.warn(
        `[maiyulao-cad] Direct fetch of official SHA256SUMS.txt failed (${err.message}); ` +
          `using user-specified GH_PROXY (${proxy}) for SHA256SUMS.txt.`
      );
      sumsText = await fetchText(proxySumsUrl, 20000);
    } else {
      throw err;
    }
  }

  const parsed = parseSha256Sums(sumsText, asset);
  if (parsed) {
    return parsed;
  }
  throw new Error(`No SHA256 entry found for ${asset} in SHA256SUMS.txt`);
}

(async () => {
  fs.mkdirSync(vendorDir, { recursive: true });
  const archivePath = path.join(vendorDir, asset);
  let verifyFailed = false;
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
        console.warn(`[maiyulao-cad] Download failed (${e.message}), trying next source...`);
      }
    }
    if (lastErr) {
      throw lastErr;
    }

    if (skipVerify) {
      console.warn(
        `[maiyulao-cad] WARNING: Skipping SHA-256 verification because MAIYULAO_SKIP_VERIFY=1 is set!`
      );
    } else {
      let expectedHash;
      try {
        expectedHash = await resolveExpectedSha256();
      } catch (err) {
        verifyFailed = true;
        throw new Error(
          `SHA-256 verification failed: could not obtain official checksum for ${asset} (${err.message}). ` +
            `Set MAIYULAO_SKIP_VERIFY=1 to bypass (unsafe).`
        );
      }
      const actualHash = await fileSha256(archivePath);
      if (actualHash !== expectedHash) {
        verifyFailed = true;
        throw new Error(
          `SHA-256 mismatch for ${asset}: expected ${expectedHash}, got ${actualHash}. Refusing to extract!`
        );
      }
      console.log(`[maiyulao-cad] SHA-256 verified: ${actualHash}`);
    }

    if (spec.ext === "tar.gz") {
      execFileSync("tar", ["-xzf", archivePath, "-C", vendorDir], { stdio: "inherit" });
    } else {
      execFileSync(
        "powershell.exe",
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          "Expand-Archive -LiteralPath $env:MYL_ARCHIVE -DestinationPath $env:MYL_DEST -Force",
        ],
        {
          stdio: "inherit",
          env: { ...process.env, MYL_ARCHIVE: archivePath, MYL_DEST: vendorDir },
        }
      );
    }
    fs.rmSync(archivePath, { force: true });
    if (process.platform !== "win32" && fs.existsSync(binDest)) {
      fs.chmodSync(binDest, 0o755);
    }
    console.log(`[maiyulao-cad] Installed native binary -> ${binDest}`);
  } catch (err) {
    fs.rmSync(archivePath, { force: true });
    if (verifyFailed) {
      console.error(`[maiyulao-cad] ERROR: ${err.message}`);
      process.exit(1);
    }
    console.warn(
      `[maiyulao-cad] Warning: could not download prebuilt binary (${err.message}).\n` +
        `  China mirror tip: GH_PROXY=https://gh-proxy.com MAIYULAO_ALLOW_MIRROR=1 npm rebuild maiyulao-cad\n` +
        `  Or install via Cargo: cargo install maiyulao-cad --no-default-features --features cli`
    );
  }
})();
