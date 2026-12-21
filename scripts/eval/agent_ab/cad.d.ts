// cad.d.ts — the whole API available to the code_js arm. Import with:
//   import * as cad from "./cad.mjs";
// Every function runs the maiyulao-cad engine and returns its parsed JSON result (an object with ok: true).
// Option keys are passed through as CLI flags: { layer: "A-WALL", loops: true } -> --layer A-WALL --loops.
// Use cad.schema("<verb>") to list a verb's exact options and output fields when unsure.
// Results can be large (hundreds of KB on real drawings): filter in your script, print only what you need.

export class CadError extends Error {
  verb: string;
  status: number;          // process exit code: 1 runtime/parse error, 2 invalid arguments
  payload: null | {        // structured error body when available
    ok: false;
    error_code?: string;   // e.g. "INVALID_ARGS"
    message?: string;
    hint?: string;
    [k: string]: unknown;
  };
  stderr: string;
}

type Opts = Record<string, string | number | boolean | Array<string | number> | object | undefined>;
type Result = { ok: true; [k: string]: any };

/** Structure: units, layers, blocks, texts (paginated), title_block, tables, frames, degraded_hints. */
export function inspect(path: string, opts?: Opts): Result;
/** Entity search: { type?, layer?, block?, bbox?: "x1,y1,x2,y2", regex?, offset?, limit?, ... }. Paginated. */
export function query(path: string, opts?: Opts): Result;
/** Takeoff: BOM / per-layer lengths & areas; { loops: true } for closed-loop areas; { bbox, layer, block }. */
export function measure(path: string, opts?: Opts): Result;
/** Engineering QA findings (hygiene, anomalies); { domain?, standards?, bbox?, layer? }. */
export function audit(path: string, opts?: Opts): Result;
/** Revision diff between two drawings: added / removed / modified / unchanged. */
export function diff(a: string, b: string, opts?: Opts): Result;
/** Render to .png/.jpg/.pdf/.svg at `out`. */
export function render(path: string, out: string, opts?: Opts): Result;
/** Machine-readable schema of a verb (options, JSON shapes), e.g. schema("annotate") for drawing specs. */
export function schema(verb?: string): Result;

/** Create a NEW drawing (.dxf/.dwg) from a spec { units, layers, blocks, entities } — see schema("annotate").
 *  Entity types are lowercase: line, polyline, rect, circle, arc, text, mtext, insert, dimension, hatch, ... */
export function create(spec: object, out: string, opts?: Opts): Result;
/** Apply an edit transaction to `path` and write the result to a NEW file `out` (input is never overwritten). */
export function edit(path: string, transaction: object, out: string, opts?: Opts): Result;
/** Add review notes [{ x, y, message, radius?, severity? }] to a copy of `path`. */
export function note(path: string, out: string, notes: object[], opts?: Opts): Result;
/** Escape hatch: any verb with positional args and options. */
export function run(verb: string, positional?: string[], opts?: Opts, io?: { input?: string }): Result;
