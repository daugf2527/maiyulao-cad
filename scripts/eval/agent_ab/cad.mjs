// Thin JS API over the maiyulao-cad CLI for the "code_js" arm of the agent A/B (eval-only, never shipped).
// It is also the draft contract for a future in-binary `require("cad")`: if the embedded VM ever lands it
// must expose the same functions with the same semantics, so A/B results stay comparable.
// Every call runs `maiyulao-cad <verb> ... --json` and returns the parsed JSON; failures throw CadError.
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const BIN = process.env.CAD_AB_BIN || "maiyulao-cad";
const MAX_BUFFER = 512 * 1024 * 1024;

export class CadError extends Error {
  constructor(verb, status, payload, stderr) {
    const reason = payload?.message || payload?.error?.message || payload?.error || stderr?.trim().split("\n").pop();
    const code = payload?.error_code ? `[${payload.error_code}] ` : "";
    super(`cad.${verb} failed (exit ${status}): ${code}${typeof reason === "string" ? reason : JSON.stringify(reason)}`);
    this.verb = verb;
    this.status = status;
    this.payload = payload; // full JSON error body (code, hint, available...) when the CLI produced one
    this.stderr = stderr;
  }
}

const kebab = (key) => key.replace(/[A-Z]/g, (c) => "-" + c.toLowerCase()).replace(/_/g, "-");

function flags(opts = {}) {
  const argv = [];
  for (const [key, value] of Object.entries(opts)) {
    if (value === undefined || value === null || value === false) continue;
    const flag = "--" + kebab(key);
    if (value === true) argv.push(flag);
    else if (Array.isArray(value)) for (const v of value) argv.push(flag, String(v));
    else if (typeof value === "object") argv.push(flag, JSON.stringify(value));
    else argv.push(flag, String(value));
  }
  return argv;
}

/** Low-level escape hatch: run any verb with positional args and an options object. */
export function run(verb, positional = [], opts = {}, { input } = {}) {
  const argv = [verb, ...positional.map(String), ...flags(opts), "--json"];
  const r = spawnSync(BIN, argv, { input, encoding: "utf8", maxBuffer: MAX_BUFFER });
  if (r.error) throw new CadError(verb, -1, null, String(r.error));
  let data = null;
  try {
    data = JSON.parse(r.stdout);
  } catch {
    data = null;
  }
  if (r.status !== 0 || data === null || data.ok === false) throw new CadError(verb, r.status, data, r.stderr);
  return data;
}

export const inspect = (path, opts) => run("inspect", [path], opts);
export const query = (path, opts) => run("query", [path], opts);
export const measure = (path, opts) => run("measure", [path], opts);
export const audit = (path, opts) => run("audit", [path], opts);
export const diff = (a, b, opts) => run("diff", [a, b], opts);
export const render = (path, out, opts = {}) => run("render", [path], { ...opts, out });
export const schema = (verb) => run("schema", verb ? [verb] : []);

/** Create a new drawing from a JSON spec object (see `schema("annotate")`). `out` must be a new .dxf/.dwg path. */
export const create = (spec, out, opts = {}) =>
  run("annotate", [], { ...opts, create: "-", out }, { input: JSON.stringify(spec) });

/** Apply a JSON edit transaction to `path`, writing a copy to `out` (the input is never overwritten). */
export const edit = (path, transaction, out, opts = {}) =>
  run("annotate", [path], { ...opts, edit: "-", out }, { input: JSON.stringify(transaction) });

/** Add review notes [{x, y, message, radius?, severity?}] to a copy of `path`. */
export function note(path, out, notes, opts = {}) {
  const dir = mkdtempSync(join(tmpdir(), "cad-notes-"));
  const file = join(dir, "notes.json");
  writeFileSync(file, JSON.stringify(notes));
  try {
    return run("annotate", [path], { ...opts, out, notesJson: file });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}
