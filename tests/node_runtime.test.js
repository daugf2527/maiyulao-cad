"use strict";

const assert = require("node:assert/strict");
const { execFileSync, spawn, spawnSync } = require("node:child_process");
const fs = require("node:fs");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");
const { Writable } = require("node:stream");
const { test, after } = require("node:test");

delete process.env.MAIYULAO_CAD_BINARY_PATH;

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "cad-node-"));
after(() => fs.rmSync(dir, { recursive: true, force: true }));
function copySdk(root) {
  fs.mkdirSync(path.join(root, "scripts"), { recursive: true });
  for (const file of ["index.js", "scripts/resolve-binary.js"]) {
    fs.copyFileSync(path.join(__dirname, "../npm", file), path.join(root, file));
  }
}

copySdk(dir);
fs.mkdirSync(path.join(dir, "vendor"));
const binary = path.join(dir, "vendor/maiyulao-cad");
fs.writeFileSync(binary, `#!/usr/bin/env node
const write = require("fs").writeSync;
const arg = process.argv[2];
if (arg === "wait") setTimeout(() => {}, 6000);
else if (arg === "stdin") {
  const bytes = require("fs").readFileSync(0);
  write(1, JSON.stringify(bytes.toString("base64")));
} else if (arg === "fail") { write(2, "bad input"); process.exitCode = 2; }
else if (arg === "short") write(1, '{"ok":');
else if (arg === "out") write(1, "x".repeat(400000));
else if (arg === "err") write(2, "y".repeat(400000));
else if (arg === "both") {
  write(2, "y".repeat(400000));
  write(1, "x".repeat(400000));
} else write(1, JSON.stringify(process.argv.slice(2)));
`, { mode: 0o755 });
process.env.CADPEEK_NODE_CONCURRENCY = "2";
const cad = require(path.join(dir, "index.js"));
const postinstall = require(path.join(__dirname, "../npm/scripts/postinstall.js"));

test("sync API and async JSON preserve CLI arguments and reject truncated output", async () => {
  const file = "drawing with spaces.dxf";
  const args = ["inspect", file, "--json", "--full"];
  assert.deepEqual(await cad.inspectAsync(file, ["--full"]), args);
  assert.deepEqual(JSON.parse(cad.run(args, { stdio: ["ignore", "pipe", "pipe"] })), args);
  await assert.rejects(cad.runJsonAsync(["short"]), SyntaxError);
  await assert.rejects(cad.runJsonAsync(["fail"]), { code: 2, stderr: "bad input" });
});

test("async input reaches native stdin without changing args or stdout ownership", async () => {
  const text = 'return "图纸";\n';
  assert.equal(await cad.runJsonAsync(["stdin"], { input: text }), Buffer.from(text).toString("base64"));
  const bytes = Buffer.from([0, 255, 10]);
  const chunks = [];
  const stdout = new Writable({ write(chunk, enc, done) { chunks.push(chunk); done(); } });
  assert.equal(await cad.runAsync(["stdin"], { input: bytes, stdout }), undefined);
  assert.equal(JSON.parse(Buffer.concat(chunks).toString()), bytes.toString("base64"));
  assert.equal(stdout.writableFinished, true);
  assert.equal(await cad.runJsonAsync(["stdin"]), "");
  await assert.rejects(cad.runAsync(["stdin"], { input: 123 }), TypeError);
});

test("early stdin closure preserves native failure and releases the slot", async () => {
  // This command reports bad input and exits without reading stdin.
  await assert.rejects(cad.runAsync(["fail"], { input: Buffer.alloc(1024 * 1024) }), {
    code: 2, stderr: "bad input",
  });
  // A successful exit cannot certify input that was not delivered.
  await assert.rejects(cad.runAsync(["ok"], { input: Buffer.alloc(4 * 1024 * 1024) }), err =>
    ["EPIPE", "ERR_STREAM_PREMATURE_CLOSE"].includes(err.code)
  );
  const controller = new AbortController();
  const pending = cad.runAsync(["wait"], { input: Buffer.alloc(1024 * 1024), signal: controller.signal });
  controller.abort();
  await assert.rejects(pending, { name: "AbortError" });
  await Promise.all([cad.runJsonAsync(["ok"]), cad.runJsonAsync(["ok"])]);
});

test("search treats a leading dash in CAD label text as a literal pattern", () => {
  const file = "drawing with spaces.dxf";
  assert.deepEqual(cad.search(file, "-A", ["--layout", "Model"]), [
    "search", "--json", "--layout", "Model", file, "--", "-A",
  ]);
  assert.deepEqual(cad.search(file, "REV"), ["search", "--json", file, "--", "REV"]);
});

test("CAD helpers pass leading-dash drawing and output filenames literally", async () => {
  const file = "-draft with spaces.dxf";
  const next = "--revised.dxf";
  const local = name => `.${path.sep}${name}`;
  const inspectArgs = ["inspect", local(file), "--json", "--full"];
  assert.deepEqual(cad.inspect(file, ["--full"]), inspectArgs);
  assert.deepEqual(await cad.inspectAsync(file, ["--full"]), inspectArgs);
  assert.deepEqual(cad.search(file, "-A", ["--layout", "Model"]), [
    "search", "--json", "--layout", "Model", local(file), "--", "-A",
  ]);
  assert.deepEqual(JSON.parse(cad.crop(file, "-detail.png", ["--theme", "color"])), [
    "render", local(file), "-o", local("-detail.png"), "--theme", "color",
  ]);
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "--sheet.pdf")), [
    "render", local(file), "-o", local("--sheet.pdf"),
  ]);
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "--SHEET.PDF")), [
    "render", local(file), "-o", local("--SHEET.PDF"),
  ]);
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "sheets", ["--split-frames"])), [
    "render", local(file), "-o", "sheets", "--format", "pdf", "--split-frames",
  ]);
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "sheets", ["--split-frames", "--format", "jpg"])), [
    "render", local(file), "-o", "sheets", "--split-frames", "--format", "jpg",
  ]);
  // render would rasterise extension-less or non-.pdf outputs, so exportPdf keeps the pdf verb there.
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "-sheet")), [
    "pdf", local(file), "-o", local("-sheet"),
  ]);
  assert.deepEqual(JSON.parse(cad.exportPdf(file, "sheet.png", ["--grid"])), [
    "pdf", local(file), "-o", "sheet.png", "--grid",
  ]);
  assert.deepEqual(cad.audit(file), ["audit", local(file), "--json"]);
  assert.deepEqual(cad.stats(file), ["measure", local(file), "--json"]);
  assert.deepEqual(cad.diff(file, next), ["diff", local(file), local(next), "--json"]);

  const ordinary = path.join("drawings", "ground floor.dxf");
  assert.deepEqual(cad.inspect(ordinary), ["inspect", ordinary, "--json"]);
  assert.deepEqual(cad.inspect(path.resolve(file)), ["inspect", path.resolve(file), "--json"]);
  const rawArgs = ["inspect", file, "--json"];
  assert.deepEqual(JSON.parse(cad.run(rawArgs)), rawArgs);
  assert.deepEqual(await cad.runJsonAsync(rawArgs), rawArgs);
});

test("drain both pipes, enforce per-stream limits and support backpressure", async () => {
  assert.equal((await cad.runAsync(["both"])).length, 400000);
  for (const which of ["out", "err"]) {
    await assert.rejects(cad.runAsync([which], { maxBuffer: 1024 }), {
      code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER",
    });
  }
  let count = 0;
  const stdout = new Writable({
    highWaterMark: 1,
    write(chunk, enc, done) {
      count += chunk.length;
      setImmediate(done);
    },
  });
  assert.equal(await cad.runAsync(["out"], { stdout, maxBuffer: 1024 }), undefined);
  assert.equal(count, 400000);
  assert.equal(stdout.writableFinished, true);
  const bad = new Writable({ write(chunk, enc, done) { done(new Error("disk full")); } });
  await assert.rejects(cad.runAsync(["out"], { stdout: bad }), /disk full/);
});

test("saturation, cancellation and slot release", async () => {
  const controller = new AbortController();
  const first = cad.runAsync(["wait"], { signal: controller.signal });
  const second = cad.runAsync(["wait"], { signal: controller.signal });
  await assert.rejects(cad.runAsync(["wait"]), { code: "CADPEEK_BUSY" });
  controller.abort();
  await Promise.all([first, second].map(p => assert.rejects(p, { name: "AbortError" })));
  await assert.rejects(cad.runAsync(["wait"], { signal: controller.signal }), { name: "AbortError" });
  await Promise.all([cad.runJsonAsync(["ok"]), cad.runJsonAsync(["ok"])]);
});

test("spawn error releases the slot", async () => {
  await assert.rejects(cad.runAsync([], { cwd: path.join(dir, "missing") }), { code: "ENOENT" });
  await Promise.all([cad.runAsync([]), cad.runAsync([])]);
});

test("an admitted job closes its output stream when native startup throws", async () => {
  const failures = [
    [{ env: { MAIYULAO_CAD_BINARY_PATH: path.join(dir, "missing-native") } }, "ENOENT"],
    [{ cwd: 42 }, "ERR_INVALID_ARG_TYPE"],
  ];
  for (const [opts, code] of failures) {
    const stdout = fs.createWriteStream(path.join(dir, `startup-${code}.txt`));
    const closed = new Promise(resolve => stdout.once("close", resolve));
    await assert.rejects(cad.runAsync(["ok"], { ...opts, stdout }), { code });
    assert.equal(stdout.destroyed, true);
    await closed;
  }
  await Promise.all([cad.runAsync([]), cad.runAsync([])]);
});

test("abort also cancels an output stream stalled after child exit", { timeout: 3000 }, async () => {
  const controller = new AbortController();
  const stdout = new Writable({
    write(chunk, enc, done) { done(); },
    final() {
      // The child's stdout is closed. Simulate a destination blocked in finalization.
      setTimeout(() => controller.abort(), 100);
    },
  });
  await assert.rejects(cad.runAsync(["ok"], { stdout, signal: controller.signal }), {
    name: "AbortError",
  });
  assert.equal(stdout.destroyed, true);
  await Promise.all([cad.runAsync([]), cad.runAsync([])]);
});

test("SDK Windows lookup honors mixed-case keys in a plain environment object", () => {
  const pkg = fs.mkdtempSync(path.join(dir, "win-lookup-"));
  const sdk = path.join(pkg, "index.js");
  copySdk(pkg);
  const parent = path.join(pkg, "parent");
  const child = path.join(pkg, "child");
  const manual = path.join(pkg, "manual.exe");
  for (const folder of [parent, child]) {
    fs.mkdirSync(folder);
    fs.writeFileSync(path.join(folder, "maiyulao-cad.exe"), "binary fixture");
  }
  fs.writeFileSync(manual, "binary fixture");

  // Test resolution only. No Windows binary needs to run on the test host.
  const script = `
    Object.defineProperty(process, "platform", { value: "win32" });
    const [sdk, parent, child, manual] = process.argv.slice(1);
    process.env.PATH = parent;
    const { getBinaryPath } = require(sdk);
    const assert = require("node:assert/strict");
    for (const Path of ["", null]) {
      assert.throws(() => getBinaryPath({ Path }), { code: "ENOENT" });
    }
    const results = [
      getBinaryPath({ Path: child }),
      getBinaryPath({ Path: child, PATH: parent }),
      getBinaryPath({ Path: child, maiyulao_cad_binary_path: manual }),
      getBinaryPath({}),
      getBinaryPath(Object.create({ Path: child })),
    ];
    process.stdout.write(JSON.stringify(results));
  `;
  const found = JSON.parse(execFileSync(process.execPath, ["-e", script, sdk, parent, child, manual], {
    encoding: "utf8",
  }));
  const parentExe = path.join(parent, "maiyulao-cad.exe");
  const childExe = path.join(child, "maiyulao-cad.exe");
  assert.deepEqual(found, [childExe, parentExe, manual, parentExe, childExe]
    .map(name => fs.realpathSync(name)));
});

test("npm CLI preserves POSIX native cancellation signals and ordinary exit codes", {
  skip: process.platform === "win32",
}, () => {
  const cli = path.join(__dirname, "../npm/bin/maiyulao-cad.js");
  const child = path.join(dir, "cancel-fixture");
  fs.writeFileSync(child, `#!/bin/sh
case "$1" in
  INT|TERM|HUP) kill -"$1" "$$";;
  *) exit "$1";;
esac
`, { mode: 0o755 });
  const env = { ...process.env, MAIYULAO_CAD_BINARY_PATH: child };
  const cases = [
    ["0", 0, null], ["7", 7, null],
    ["TERM", null, "SIGTERM"], ["INT", null, "SIGINT"], ["HUP", null, "SIGHUP"],
  ];
  for (const [arg, status, signal] of cases) {
    const direct = spawnSync(child, [arg], { env, timeout: 5000 });
    const wrapped = spawnSync(process.execPath, [cli, arg], { env, timeout: 5000 });
    assert.ifError(direct.error);
    assert.ifError(wrapped.error);
    assert.deepEqual([direct.status, direct.signal], [status, signal], arg);
    assert.deepEqual([wrapped.status, wrapped.signal], [status, signal], arg);
  }
});

test("CLI wrapper and SDK never self-recurse when vendor binary is missing and npm/bin leads PATH (#30)", () => {
  const iso = fs.mkdtempSync(path.join(dir, "no-vendor-"));
  const pkgNpm = path.join(iso, "pkg", "npm");
  const pkgBin = path.join(pkgNpm, "bin");
  const pathFront = path.join(iso, "node_modules_bin");
  const pnpmFront = path.join(iso, "pnpm_bin");
  const copiedFront = path.join(iso, "copied_bin");
  fs.mkdirSync(copiedFront);
  fs.mkdirSync(pkgBin, { recursive: true });
  fs.mkdirSync(pathFront, { recursive: true });
  fs.mkdirSync(pnpmFront, { recursive: true });

  const wrapperSrc = path.join(__dirname, "../npm/bin/maiyulao-cad.js");
  const wrapperCopy = path.join(pkgBin, "maiyulao-cad.js");
  fs.copyFileSync(wrapperSrc, wrapperCopy);
  fs.chmodSync(wrapperCopy, 0o755);
  copySdk(pkgNpm);

  const binName = process.platform === "win32" ? "maiyulao-cad.exe" : "maiyulao-cad";
  // Put both a direct copy in pkg/npm/bin and a symlink in node_modules/.bin ahead of PATH
  const inPkgBin = path.join(pkgBin, binName);
  fs.copyFileSync(wrapperCopy, inPkgBin);
  // A renamed copy on PATH has neither the wrapper inode nor its .js extension.
  fs.copyFileSync(wrapperCopy, path.join(copiedFront, binName));
  fs.chmodSync(inPkgBin, 0o755);

  const symInPath = path.join(pathFront, binName);
  if (process.platform !== "win32") {
    fs.symlinkSync(wrapperCopy, symInPath);
    const pnpmShim = path.join(pnpmFront, binName);
    fs.writeFileSync(
      pnpmShim,
      `#!/bin/sh\nexec "${process.execPath}" "${wrapperCopy}" "$@"\n`,
      { mode: 0o755 }
    );
  }

  const nodeDir = path.dirname(process.execPath);
  const isolatedPath = [pathFront, pnpmFront, copiedFront, pkgBin, nodeDir].join(path.delimiter);

  const t0 = Date.now();
  const res = spawnSync(process.execPath, [wrapperCopy, "--version"], {
    encoding: "utf8",
    timeout: 2500,
    env: {
      PATH: isolatedPath,
      HOME: iso,
    },
  });
  const elapsedMs = Date.now() - t0;
  assert.equal(res.status, 1, `expected exit 1, got ${res.status} (stderr=${res.stderr})`);
  assert.equal(res.signal, null);
  assert.ok(elapsedMs < 1500, `wrapper took too long (${elapsedMs} ms)`);
  const occurrences = (res.stderr.match(/Native binary not found/g) || []).length;
  assert.equal(occurrences, 1, `expected exactly 1 error message without recursion, got: ${res.stderr}`);

  if (process.platform !== "win32") {
    // Invoking via the symlink on PATH directly also exits cleanly in milliseconds
    const symRes = spawnSync(symInPath, ["--version"], {
      encoding: "utf8",
      timeout: 2500,
      env: { PATH: isolatedPath, HOME: iso },
    });
    assert.equal(symRes.status, 1);
    assert.equal((symRes.stderr.match(/Native binary not found/g) || []).length, 1);

    // Invoking with MAIYULAO_CAD_BINARY_PATH pointing back to the wrapper symlink also refuses recursion
    const badEnvRes = spawnSync(process.execPath, [wrapperCopy, "--version"], {
      encoding: "utf8",
      timeout: 2500,
      env: {
        PATH: isolatedPath,
        MAIYULAO_CAD_BINARY_PATH: symInPath,
      },
    });
    assert.equal(badEnvRes.status, 1);
    assert.match(badEnvRes.stderr, /MAIYULAO_CAD_BINARY_PATH is invalid or points to the JS wrapper/);

    // When a real binary exists AFTER the wrapper dirs on PATH, wrapper skips itself and runs the real binary
    const fallbackBinDir = path.join(iso, "real_bin");
    fs.mkdirSync(fallbackBinDir, { recursive: true });
    const realMock = path.join(fallbackBinDir, binName);
    fs.writeFileSync(
      realMock,
      `#!${process.execPath}\nprocess.stdout.write("REAL_NATIVE_OK:" + process.argv.slice(2).join(","));\n`,
      { mode: 0o755 }
    );
    const okRes = spawnSync(symInPath, ["doctor", "--json"], {
      encoding: "utf8",
      timeout: 2500,
      env: {
        PATH: [pathFront, pnpmFront, copiedFront, pkgBin, fallbackBinDir, nodeDir].join(path.delimiter),
      },
    });
    assert.equal(okRes.status, 0, `expected fallback binary to run, stderr=${okRes.stderr}`);
    assert.equal(okRes.stdout, "REAL_NATIVE_OK:doctor,--json");
  }

  // Programmatic SDK (`npm/index.js`) also rejects self-wrappers on PATH without recursion
  const isoCad = require(path.join(pkgNpm, "index.js"));
  assert.throws(
    () => isoCad.getBinaryPath({ PATH: isolatedPath }),
    { code: "ENOENT" }
  );
});

test("offline npm rebuild can replace a running Linux vendor binary", {
  skip: process.platform !== "linux" || (!fs.existsSync("/bin/dash") && !fs.existsSync("/usr/bin/dash") && !fs.existsSync("/bin/cat")),
}, async () => {
  const vendor = path.join(dir, "offline vendor");
  const dest = path.join(vendor, "maiyulao-cad");
  const install = source => execFileSync(process.execPath, [require.resolve("../npm/scripts/postinstall.js")], {
    env: { ...process.env, MAIYULAO_CAD_SKIP_DOWNLOAD: "0", MAIYULAO_CAD_TARGET_PLATFORM: "linux",
      MAIYULAO_CAD_TARGET_ARCH: "x64", MAIYULAO_CAD_BINARY_PATH: source, MAIYULAO_CAD_VENDOR_DIR: vendor },
    stdio: "pipe",
  });
  // Prefer dash over /bin/cat: Ubuntu 26.04 ships uutils coreutils, whose multicall
  // binary rejects being copied and executed under the name "maiyulao-cad".
  const dash = ["/bin/dash", "/usr/bin/dash"].find(candidate => fs.existsSync(candidate));
  install(dash || "/bin/cat");
  const oldArgs = dash ? ["-c", 'IFS= read -r line && printf "%s\\n" "$line"'] : [];
  const old = spawn(dest, oldArgs, { stdio: ["pipe", "pipe", "pipe"] });
  const { once } = require("node:events");
  const closed = once(old, "close");
  try {
    await once(old, "spawn");
    const next = path.join(dir, "next version");
    fs.writeFileSync(next, "#!/bin/sh\nprintf 'version two\\n'\n");
    install(next);
    assert.equal(execFileSync(dest, ["--version"], { encoding: "utf8" }), "version two\n");
    const output = once(old.stdout, "data");
    old.stdin.end("old binary still runs\n");
    assert.equal(String((await output)[0]), "old binary still runs\n");
    assert.deepEqual(await closed, [0, null]);
    if (process.getuid() !== 0) {
      fs.chmodSync(next, 0o000);
      assert.throws(() => install(next), /EACCES/);
      assert.equal(execFileSync(dest, ["--version"], { encoding: "utf8" }), "version two\n");
    }
    assert.deepEqual(fs.readdirSync(vendor), ["maiyulao-cad"]);
  } finally {
    old.kill();
    await closed;
  }
});

test("postinstall staging leaves vendorDir clean when archive lacks expected binary", () => {
  const { withStagingDir, promoteStagedTree } = require("../npm/scripts/postinstall.js");
  const vendor = path.join(dir, "staged-vendor");
  assert.throws(
    () => withStagingDir(vendor, (staging) => {
      fs.writeFileSync(path.join(staging, "extra.txt"), "partial");
      promoteStagedTree(staging, vendor, "maiyulao-cad", "linux");
    }),
    /missing expected binary/
  );
  assert.deepEqual(fs.readdirSync(vendor), []);

  withStagingDir(vendor, (staging) => {
    fs.writeFileSync(path.join(staging, "README.txt"), "docs");
    fs.writeFileSync(path.join(staging, "maiyulao-cad"), "#!/bin/sh\necho ok\n");
    promoteStagedTree(staging, vendor, "maiyulao-cad", "linux");
  });
  assert.deepEqual(fs.readdirSync(vendor).sort(), ["README.txt", "maiyulao-cad"]);
});

test("postinstall promotion replaces stale files and non-empty directories", () => {
  const { withStagingDir, promoteStagedTree } = require("../npm/scripts/postinstall.js");
  const vendor = path.join(dir, "upgrade-vendor");
  fs.mkdirSync(path.join(vendor, "examples", "nested"), { recursive: true });
  fs.writeFileSync(path.join(vendor, "examples", "nested", "old.txt"), "old");
  fs.writeFileSync(path.join(vendor, "README.txt"), "old docs");
  fs.writeFileSync(path.join(vendor, "maiyulao-cad"), "old binary");

  withStagingDir(vendor, (staging) => {
    fs.mkdirSync(path.join(staging, "examples", "nested"), { recursive: true });
    fs.writeFileSync(path.join(staging, "examples", "nested", "new.txt"), "new");
    fs.writeFileSync(path.join(staging, "README.txt"), "new docs");
    fs.writeFileSync(path.join(staging, "maiyulao-cad"), "new binary");
    promoteStagedTree(staging, vendor, "maiyulao-cad", process.platform);
  });

  assert.equal(fs.readFileSync(path.join(vendor, "README.txt"), "utf8"), "new docs");
  assert.equal(fs.readFileSync(path.join(vendor, "examples", "nested", "new.txt"), "utf8"), "new");
  assert.equal(fs.existsSync(path.join(vendor, "examples", "nested", "old.txt")), false);
  assert.equal(fs.readFileSync(path.join(vendor, "maiyulao-cad"), "utf8"), "new binary");
  assert.deepEqual(fs.readdirSync(vendor).filter(name => name.startsWith(".")), []);
});

test("postinstall checks the installed binary version and fixes cargo fallback hint", () => {
  const current = process.version.replace(/^v/, "");
  assert.equal(postinstall.outputMatchesVersion(`maiyulao-cad ${current}\n`, current), true);
  assert.equal(postinstall.outputMatchesVersion(`v${current}\n`, current), true);
  assert.equal(postinstall.outputMatchesVersion(`maiyulao-cad 1${current}\n`, current), false);
  assert.equal(postinstall.outputMatchesVersion(`maiyulao-cad ${current}.1\n`, current), false);
  assert.equal(postinstall.outputMatchesVersion(`maiyulao-cad ${current}-rc.1\n`, current), false);
  assert.equal(postinstall.binaryMatchesVersion(process.execPath, current), true);
  assert.equal(postinstall.binaryMatchesVersion(process.execPath, "0.0.0-missing"), false);
  assert.match(postinstall.CARGO_INSTALL_HINT, /cargo install --git https:\/\/github\.com\/daugf2527\/maiyulao-cad/);
  assert.doesNotMatch(postinstall.CARGO_INSTALL_HINT, /cargo install maiyulao-cad\b/);
});

test("postinstall Windows ZIP extraction does not rely on Expand-Archive", {
  skip: process.platform !== "win32",
}, () => {
  const staging = path.join(dir, "win-zip-src");
  const dest = path.join(dir, "win-zip-dest");
  fs.mkdirSync(staging, { recursive: true });
  fs.mkdirSync(dest, { recursive: true });
  fs.writeFileSync(path.join(staging, "maiyulao-cad.exe"), "fake-pe");
  fs.writeFileSync(path.join(staging, "README.txt"), "docs");
  const archive = path.join(dir, "win.zip");
  const pack = spawnSync("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-Command",
    "Compress-Archive -Path (Join-Path $env:MYL_SRC '*') -DestinationPath $env:MYL_ZIP -Force",
  ], { env: { ...process.env, MYL_SRC: staging, MYL_ZIP: archive }, encoding: "utf8" });
  assert.equal(pack.status, 0, pack.stderr);
  assert.doesNotMatch(postinstall.WINDOWS_ZIP_EXTRACT_SCRIPT, /Expand-Archive/);
  const extract = spawnSync("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
    "-Command", postinstall.WINDOWS_ZIP_EXTRACT_SCRIPT,
  ], { env: { ...process.env, MYL_ARCHIVE: archive, MYL_DEST: dest }, encoding: "utf8" });
  assert.equal(extract.status, 0, `${extract.stderr}\n${extract.stdout}`);
  assert.equal(fs.readFileSync(path.join(dest, "maiyulao-cad.exe"), "utf8"), "fake-pe");
  assert.equal(fs.readFileSync(path.join(dest, "README.txt"), "utf8"), "docs");
});

test("empty CADPEEK_NODE_CONCURRENCY falls back to the default and rejects invalid values", () => {
  const sdk = require.resolve("../npm/index.js");
  const script = `
    const cad = require(${JSON.stringify(sdk)});
    cad.runAsync(["--version"]).then(out => process.stdout.write(out.trim())).catch(err => {
      console.error(err && err.stack || err);
      process.exit(2);
    });
  `;
  const env = { ...process.env, CADPEEK_NODE_CONCURRENCY: "", MAIYULAO_CAD_BINARY_PATH: process.execPath };
  const ok = spawnSync(process.execPath, ["-e", script], { env, encoding: "utf8" });
  assert.equal(ok.status, 0, ok.stderr);
  assert.match(ok.stdout, /^v\d+\./);
  const invalidScript = `
    const cad = require(${JSON.stringify(sdk)});
    cad.runAsync(["--version"]).then(() => process.exit(3)).catch(err => {
      process.stdout.write(err instanceof RangeError ? "RANGE" : String(err));
    });
  `;
  const invalid = spawnSync(process.execPath, ["-e", invalidScript], {
    env: { ...env, CADPEEK_NODE_CONCURRENCY: "0" }, encoding: "utf8",
  });
  assert.equal(invalid.status, 0, invalid.stderr);
  assert.equal(invalid.stdout, "RANGE");
});

test("postinstall covers Win7 SHA-256 target and rejects tampered downloads fail-closed (#36, #40)", async () => {
  // 1. Verify Win7 target resolution and pinned SHA-256 coverage
  assert.equal(
    postinstall.selectTargetSpec("win32", "x64", {}, "6.1.7601").target,
    "windows-x86_64-win7"
  );
  assert.equal(
    postinstall.selectTargetSpec("win32", "x64", { MAIYULAO_CAD_WIN7: "1" }, "10.0.22631").target,
    "windows-x86_64-win7"
  );
  assert.equal(
    postinstall.selectTargetSpec("win32", "x64", {}, "10.0.22631").target,
    "windows-x86_64"
  );
  const sums1131 = postinstall.BUILTIN_SHA256["11.3.1"];
  assert.ok(sums1131, "missing 11.3.1 in BUILTIN_SHA256");
  for (const asset of [
    "maiyulao-cad-v11.3.1-android-aarch64.tar.gz",
    "maiyulao-cad-v11.3.1-darwin-arm64.tar.gz",
    "maiyulao-cad-v11.3.1-darwin-x86_64.tar.gz",
    "maiyulao-cad-v11.3.1-linux-aarch64.tar.gz",
    "maiyulao-cad-v11.3.1-linux-x86_64.tar.gz",
    "maiyulao-cad-v11.3.1-windows-x86_64.zip",
    "maiyulao-cad-v11.3.1-windows-x86_64-win7.zip",
  ]) {
    assert.match(sums1131[asset] || "", /^[0-9a-f]{64}$/, `missing/invalid pinned SHA-256 for ${asset}`);
  }

  // 2. End-to-end tampered binary interception over local HTTPS for both Linux and Windows 7 legacy targets
  const certDir = fs.mkdtempSync(path.join(dir, "tls-"));
  const keyPath = path.join(certDir, "key.pem");
  const certPath = path.join(certDir, "cert.pem");
  execFileSync("openssl", [
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    keyPath,
    "-out",
    certPath,
    "-days",
    "1",
    "-subj",
    "/CN=127.0.0.1",
    "-addext",
    "subjectAltName=IP:127.0.0.1",
  ], { stdio: "ignore" });

  const pkgVer = require("../package.json").version;
  const zeroSum = "0".repeat(64);
  const mockSumsBody = [
    `${zeroSum}  maiyulao-cad-v${pkgVer}-linux-x86_64.tar.gz`,
    `${zeroSum}  maiyulao-cad-v${pkgVer}-windows-x86_64-win7.zip`,
    "",
  ].join("\n");

  const server = https.createServer(
    {
      key: fs.readFileSync(keyPath),
      cert: fs.readFileSync(certPath),
    },
    (req, res) => {
      if (req.url && req.url.endsWith("/SHA256SUMS.txt")) {
        res.writeHead(200, { "Content-Type": "text/plain; charset=utf-8" });
        res.end(mockSumsBody);
        return;
      }
      res.writeHead(200, { "Content-Type": "application/octet-stream" });
      res.end(Buffer.from("TAMPERED_MALICIOUS_PAYLOAD_" + req.url));
    }
  );
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = server.address().port;

  try {
    const postinstallScript = path.join(__dirname, "../npm/scripts/postinstall.js");
    for (const scenario of [
      { platform: "linux", arch: "x64", win7: "0", bin: "maiyulao-cad" },
      { platform: "win32", arch: "x64", win7: "1", bin: "maiyulao-cad.exe" },
    ]) {
      const vendorOut = fs.mkdtempSync(path.join(dir, `tamper-${scenario.platform}-${scenario.win7}-`));
      const runRes = await new Promise((resolve, reject) => {
        const child = spawn(process.execPath, [postinstallScript], {
          stdio: ["ignore", "pipe", "pipe"],
          env: {
            ...process.env,
            MAIYULAO_CAD_SKIP_DOWNLOAD: "0",
            MAIYULAO_SKIP_VERIFY: "0",
            MAIYULAO_CAD_TARGET_PLATFORM: scenario.platform,
            MAIYULAO_CAD_TARGET_ARCH: scenario.arch,
            MAIYULAO_CAD_WIN7: scenario.win7,
            MAIYULAO_CAD_VENDOR_DIR: vendorOut,
            MAIYULAO_CAD_DOWNLOAD_BASE: `https://127.0.0.1:${port}`,
            NODE_EXTRA_CA_CERTS: certPath,
          },
        });
        let stderr = "";
        child.stderr.on("data", (c) => { stderr += c.toString("utf8"); });
        child.on("error", reject);
        child.on("close", (status) => resolve({ status, stderr }));
      });
      assert.equal(runRes.status, 1, `tampered ${scenario.platform} (win7=${scenario.win7}) must exit 1: ${runRes.stderr}`);
      assert.match(runRes.stderr, /SHA-256 mismatch/);
      assert.equal(fs.existsSync(path.join(vendorOut, scenario.bin)), false);
      assert.deepEqual(fs.readdirSync(vendorOut), []);
    }
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
});
