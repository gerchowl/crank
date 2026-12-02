// The outline's words for the tree and its declarations (DESIGN §5.7; ADR-0008 §2.5, §2.12): a row reads its target as
// written, a variable by its name with the core's value beside it ("On · $on (4:00) · $thr (95 %)"), an auto ramp's
// pinned end as "auto" ("Warm-up · 8:00 · ramp auto → 75 %"), and a declaration as "$thr = 95 %" or, for an
// expression, "$rest = $on / 2 · 2:00". The values are the core's (`CompiledView.vars`): the app never evaluates an
// expression (ADR-0008 §2.8). A value the core has not given (the compile is pending or refused) is left out, never
// shown as 0.
import type {
  Num,
  PowerTarget,
  StepEnd,
  Unit,
  VarDecl,
  VarView,
  WorkoutBlock,
  WorkoutNode,
} from "../bindings";
import { formatDuration } from "../views/Workouts";

/** The core's value of each declared variable, by name; empty while it has given none. */
export type Values = ReadonlyMap<string, VarView>;
export const values = (vars: readonly VarView[] | null | undefined): Values =>
  new Map((vars ?? []).map((v) => [v.name, v]));
/** No values: the compile is pending or refused. */
export const NO_VALUES: Values = new Map();

/** A value of `unit` as the outline writes it: "95 %", "250 W", "4:00", "3" (a fraction of a second in seconds). */
export function valueText(unit: Unit, value: number | null): string {
  if (value === null) return "—";
  switch (unit) {
    case "pct":
      return `${value} %`;
    case "watts":
      return `${value} W`;
    case "seconds":
      return Number.isInteger(value) ? formatDuration(value) : `${value} s`;
    case "number":
      return String(value);
  }
}
/** A reference with its value: "$thr (95 %)", or "$thr" while the core has given no value. */
function bound(name: string, vals: Values): string {
  const v = vals.get(name);
  return v ? `$${name} (${valueText(v.unit, v.value)})` : `$${name}`;
}
const isRef = (n: Num | null): n is { var: string } =>
  n !== null && typeof n === "object";
/** A field: its literal by `lit`, or the reference with its value. */
const field = (n: Num | null, vals: Values, lit: (n: number) => string) =>
  n === null ? "—" : isRef(n) ? bound(n.var, vals) : lit(n);
const pct = (n: number) => `${n} %`;

function endText(e: StepEnd, vals: Values): string {
  const dur = (n: Num) => field(n, vals, formatDuration);
  switch (e.kind) {
    case "time":
      return dur(e.s);
    case "kj":
      return `${e.kj ?? "—"} kJ`;
    case "lap":
      return "lap";
    case "hr_recovery":
      return `HR < ${e.targetBpm ?? "—"} bpm, ${dur(e.minS)}–${dur(e.maxS)}`;
  }
}
/** Two ends of a range or ramp: "45–75 %" when both are numbers, else each end with its unit or value. */
function ends(a: Num | null, b: Num | null, vals: Values, sep: string) {
  return !isRef(a) && !isRef(b)
    ? `${a ?? "—"}–${b ?? "—"} %`
    : `${field(a, vals, pct)}${sep}${field(b, vals, pct)}`;
}
function targetText(t: PowerTarget, vals: Values): string {
  switch (t.kind) {
    case "pct_ftp":
      return field(t.value, vals, pct);
    case "watts":
      return field(t.value, vals, (n) => `${n} W`);
    case "range":
      return ends(t.lo, t.hi, vals, "–");
    case "ramp":
      return `ramp ${ends(t.from, t.to, vals, " → ")}`;
    case "auto_ramp": {
      // ADR-0008 §2.5: the target as written; a pinned end can differ per occurrence, so no value is shown for it.
      const end = (n: Num | null) =>
        n === null ? "auto" : field(n, vals, pct);
      return `ramp ${end(t.from)} → ${end(t.to)}`;
    }
    case "hr":
      return `${t.bpm ?? "—"} bpm`;
    case "free":
      return "free";
  }
}
/** One outline row's words: a step's label, length and target; a repeat's count and label. */
export function describe(n: WorkoutNode, vals: Values = new Map()): string {
  if (n.type === "repeat")
    return [`${field(n.count, vals, String)} ×`, n.label]
      .filter(Boolean)
      .join(" ");
  return [n.label, endText(n.end, vals), targetText(n.target, vals)]
    .filter(Boolean)
    .join(" · ");
}

/** A literal expression as written ("95 %", "4:00"); null for an expression with a name or an operator. */
function literal(d: VarDecl): string | null {
  if (d.expr.kind !== "lit") return null;
  const n = Number(d.expr.value);
  return Number.isFinite(n) ? valueText(d.expr.unit, n) : null;
}
/**
 * A Variables row (ADR-0008 §2.12): "$thr = 95 %" for a literal, "$rest = $on / 2 · 2:00" for an expression (the
 * core's text of it and its value), "$rest = …" while the core has given neither.
 */
export function declText(d: VarDecl, vals: Values): string {
  const lit = literal(d);
  if (lit !== null) return `$${d.name} = ${lit}`;
  const v = vals.get(d.name);
  return v
    ? `$${d.name} = ${v.expr} · ${valueText(v.unit, v.value)}`
    : `$${d.name} = …`;
}

/** A unit's name, as the variable form's value box describes it. */
export const UNIT_NAME: Record<Unit, string> = {
  pct: "% FTP",
  watts: "W",
  seconds: "duration",
  number: "number",
};

/**
 * A compiled block's watts in the block list (DESIGN §5.7; ADR-0008 §2.5), one rule for every block, in whole watts: a
 * steady block "150 W", a ramp "113 → 175 W", and an end pinned to its neighbour says "(auto)" after it: "113 → 238 W
 * (auto)". Empty for a block with no power target (heart rate, free).
 */
export function blockWatts(b: WorkoutBlock): string {
  if (b.powerFrom === null) return "";
  const w = (x: number | null) => (x === null ? "—" : String(Math.round(x)));
  const pinned = b.pinnedFrom || b.pinnedTo;
  // Compared as shown, in whole watts: 237.4 → 237.3 is the steady "237 W", never "237 → 237 W" (#793).
  if (!pinned && (b.powerTo === null || w(b.powerTo) === w(b.powerFrom)))
    return `${w(b.powerFrom)} W`;
  return `${w(b.powerFrom)}${b.pinnedFrom ? " (auto)" : ""} → ${w(b.powerTo)} W${b.pinnedTo ? " (auto)" : ""}`;
}
