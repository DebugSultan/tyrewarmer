// What a report may contain. Anything else is refused, so that a mistake of the program cannot send
// what nobody agreed to.

const number = (most, digits = 0) => (v) => typeof v === "number" && v >= 0 && v <= most && Number(v.toFixed(digits)) === v;
const text = (most) => (v) => typeof v === "string" && v.length <= most && /^[\x20-\x7e]*$/.test(v);
const flag = (v) => typeof v === "boolean";
const list = (most, of) => (v) => Array.isArray(v) && v.length <= most && v.every(of);
const maybe = (of) => (v) => v === null || of(v);
const has = (fields) => (v) => {
  if (typeof v !== "object" || v === null || Array.isArray(v)) return false;
  const names = Object.keys(fields);
  return Object.keys(v).length === names.length && names.every((n) => Object.hasOwn(v, n) && fields[n](v[n]));
};

const version = (v) => typeof v === "string" && /^\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(v);
/** A file of the program and a line, never a path. */
const place = (v) => typeof v === "string" && /^[a-z0-9_]{1,40}\.rs:\d{1,6}$/.test(v);
const drives = { hdd: text(64), hdd_gb: number(1e6), ssd: text(64), cache_gb: number(1e5), used_gb: number(1e5), fast: flag };

const kinds = {
  use: has({
    kind: (v) => v === "use", app: version, windows: number(1e6), errors: list(8, place),
    drives: list(16, has({ ...drives, read_gb: number(1e7), from_ssd: maybe(number(100)), damaged: number(1e9), ssd_failed: flag, stuck: flag })),
  }),
  speed: has({
    kind: (v) => v === "speed", app: version, windows: number(1e6), ...drives,
    game: maybe(text(80)), cpu: text(64), memory_gb: number(1e5),
    alone: number(1e5, 1), first: maybe(number(1e5, 1)), after: number(1e5, 1), from_ssd: number(100),
  }),
};

/** The kind of a report, or nothing if it is not one. */
export function check(r) {
  const kind = r?.kind;
  return typeof kind === "string" && Object.hasOwn(kinds, kind) && kinds[kind](r) ? kind : undefined;
}
