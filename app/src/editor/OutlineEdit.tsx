// Editing the tree from the outline (DESIGN §5.7 "Outline editing", #653): the outline's toolbar (add, duplicate,
// wrap in a repeat, unwrap, move up and down, delete) and the selected node's form (label, duration, power; a repeat's
// label and count), and a variable's form (ADR-0008 §2.12: its value, Inline, Delete). They only build the next tree
// or name the edit; WorkoutEditor commits it through the core (`print_dsl`, then `parse_dsl` of that text) as one undo
// step, or shows the core's refusal. Nothing here parses, prints or evaluates DSL.
import {
  ArrowDown,
  ArrowUp,
  Copy,
  Plus,
  Repeat2,
  Trash2,
  Ungroup,
} from "lucide-react";
import {
  useId,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import type {
  Num,
  PowerTarget,
  VarDecl,
  VarView,
  WorkoutNode,
} from "../bindings";
import { UNIT_NAME, valueText, type Values } from "./labels";
import {
  afterRemoval,
  copyNode,
  insertAfter,
  moveNode,
  nodeAt,
  pathOf,
  removeNode,
  replaceNode,
  siblingsOf,
  unwrapNode,
  wrapNode,
} from "./model";

const icon = { size: 16, strokeWidth: 1.5, "aria-hidden": true } as const;

/**
 * An outline edit: the next tree (and declarations, when it changes them: Inline, a variable's delete), the node to
 * select (and focus) once it is committed, and what to say once it is ("This step no longer uses $thr.").
 */
export interface OutlineChange {
  nodes: WorkoutNode[];
  vars?: VarDecl[];
  select: string | null;
  done?: string;
}

/** The step "Add step" inserts: 5 min at 50 % FTP, an easy block that compiles in any workout. */
export const newStep = (id: string): WorkoutNode => ({
  type: "step",
  id,
  label: null,
  end: { kind: "time", s: 300 },
  target: { kind: "pct_ftp", value: 50 },
  cadence: null,
});
/** A new repeat's count (the rider sets it in the form). */
export const WRAP_COUNT = 2;

/** The toolbar's actions on `selection` in `nodes`, in toolbar order; each null when it does not apply there. */
export function outlineActions(
  nodes: readonly WorkoutNode[],
  selection: string | null,
): {
  label: string;
  icon: ReactNode;
  /** The edit, given a source of fresh ids for the nodes it adds; null when the action does not apply. */
  change: ((fresh: () => string) => OutlineChange) | null;
}[] {
  const node = selection === null ? null : findNode(nodes, selection);
  const at = node === null ? null : siblingsOf(nodes, node.id);
  const on = (f: (n: WorkoutNode, fresh: () => string) => OutlineChange) =>
    node === null ? null : (fresh: () => string) => f(node, fresh);
  return [
    {
      label: "Add step",
      icon: <Plus {...icon} />,
      // After the selected node, in its list; at the end with nothing selected (an empty workout's first step).
      change: (fresh) => {
        const step = newStep(fresh());
        return {
          nodes: insertAfter(nodes, node?.id ?? null, step),
          select: step.id,
        };
      },
    },
    {
      label: "Duplicate",
      icon: <Copy {...icon} />,
      change: on((n, fresh) => {
        const copy = copyNode(n, fresh);
        return { nodes: insertAfter(nodes, n.id, copy), select: copy.id };
      }),
    },
    {
      label: "Wrap in repeat",
      icon: <Repeat2 {...icon} />,
      change: on((n, fresh) => {
        const id = fresh();
        return { nodes: wrapNode(nodes, n.id, WRAP_COUNT, id), select: id };
      }),
    },
    {
      label: "Unwrap",
      icon: <Ungroup {...icon} />,
      change:
        node?.type === "repeat"
          ? () => ({
              nodes: unwrapNode(nodes, node.id),
              select: node.children[0]?.id ?? null,
            })
          : null,
    },
    {
      label: "Move up",
      icon: <ArrowUp {...icon} />,
      change:
        at && at.index > 0
          ? on((n) => ({ nodes: moveNode(nodes, n.id, -1), select: n.id }))
          : null,
    },
    {
      label: "Move down",
      icon: <ArrowDown {...icon} />,
      change:
        at && at.index < at.count - 1
          ? on((n) => ({ nodes: moveNode(nodes, n.id, 1), select: n.id }))
          : null,
    },
    {
      label: "Delete",
      icon: <Trash2 {...icon} />,
      // A repeat's only child goes with its repeat: an empty repeat is no workout item (the core does not read one).
      change: on((n) => {
        const gone = soleChildOf(nodes, n.id) ?? n;
        return {
          nodes: removeNode(nodes, gone.id),
          select: afterRemoval(nodes, gone.id),
        };
      }),
    },
  ];
}
/**
 * The outermost repeat that deleting the node with `id` would leave empty: its parent when it is that repeat's only
 * child, then that repeat's parent when it is the only child there, and so on (DESIGN §5.7); null when none.
 */
export function soleChildOf(
  nodes: readonly WorkoutNode[],
  id: string,
): WorkoutNode | null {
  let p = pathOf(nodes, id);
  let empty: WorkoutNode | null = null;
  while (p && p.length > 1) {
    const parent = nodeAt(nodes, p.slice(0, -1));
    if (parent?.type !== "repeat" || parent.children.length !== 1) break;
    empty = parent;
    p = p.slice(0, -1);
  }
  return empty;
}
function findNode(nodes: readonly WorkoutNode[], id: string) {
  const p = pathOf(nodes, id);
  return p === null ? null : nodeAt(nodes, p);
}

/**
 * The outline's toolbar (WAI-ARIA APG toolbar): one tab stop, ← / → / Home / End move between the buttons that apply,
 * Enter or Space runs one. A button that does not apply to the selection is disabled; `blocked` (why the outline
 * cannot be edited now) disables them all and is said under the toolbar.
 */
export function OutlineToolbar({
  actions,
  blocked,
  controls,
  onRun,
}: {
  actions: ReturnType<typeof outlineActions>;
  blocked: string | null;
  /** The outline's id, while there is one (an empty workout has none). */
  controls: string | undefined;
  onRun: (change: (fresh: () => string) => OutlineChange) => void;
}) {
  const refs = useRef<(HTMLButtonElement | null)[]>([]);
  const [current, setCurrent] = useState(0);
  const enabled = actions
    .map((a, i) => (a.change && !blocked ? i : -1))
    .filter((i) => i >= 0);
  const stop = enabled.includes(current) ? current : (enabled[0] ?? -1);
  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    const at = enabled.indexOf(stop);
    const to =
      e.key === "ArrowRight"
        ? enabled[(at + 1) % enabled.length]
        : e.key === "ArrowLeft"
          ? enabled[(at - 1 + enabled.length) % enabled.length]
          : e.key === "Home"
            ? enabled[0]
            : e.key === "End"
              ? enabled.at(-1)
              : undefined;
    if (to === undefined) return;
    e.preventDefault();
    setCurrent(to);
    refs.current[to]?.focus();
  };
  return (
    <>
      <div
        role="toolbar"
        aria-label="Outline actions"
        aria-controls={controls}
        className="editor-outline-tools"
        onKeyDown={onKey}
      >
        {actions.map((a, i) => (
          <button
            key={a.label}
            ref={(el) => {
              refs.current[i] = el;
            }}
            type="button"
            tabIndex={i === stop ? 0 : -1}
            disabled={!a.change || blocked !== null}
            aria-describedby={blocked ? "editor-outline-blocked" : undefined}
            onFocus={() => setCurrent(i)}
            onClick={() => a.change && onRun(a.change)}
          >
            {a.icon}
            {a.label}
          </button>
        ))}
      </div>
      {blocked && (
        <p id="editor-outline-blocked" className="workouts-blocked">
          {blocked}
        </p>
      )}
    </>
  );
}

/**
 * One value field's reading: a number, or `auto` in a ramp's end (ADR-0008 §2.1: pinned to the neighbouring block).
 * A number written over a bound value unbinds it (§2.12); a box left showing `$name` keeps the reference (`nodeFrom`).
 */
type Reading = { ok: true; value: number } | { ok: false; why: string };
export function readValue(label: string, raw: string): Reading {
  const t = raw.trim();
  const n = Number(t);
  return t !== "" && Number.isFinite(n)
    ? { ok: true, value: n }
    : { ok: false, why: `${label}: enter a number` };
}
/** A ramp end's reading: a number, or `auto` (null). */
function readEnd(
  label: string,
  raw: string,
): { ok: true; value: number | null } | { ok: false; why: string } {
  if (raw.trim().toLowerCase() === "auto") return { ok: true, value: null };
  const r = readValue(label, raw);
  return r.ok ? r : { ok: false, why: `${label}: enter a number or auto` };
}

/** A form field: its accessible label, unit and value text. */
interface Field {
  key: string;
  label: string;
  unit: string;
}
/** The power fields of a target the form edits; null for one it does not (heart rate, free), which the text edits. */
function powerFields(t: PowerTarget): Field[] | null {
  switch (t.kind) {
    case "pct_ftp":
      return [{ key: "value", label: "Power", unit: "% FTP" }];
    case "watts":
      return [{ key: "value", label: "Power", unit: "W" }];
    case "ramp":
    case "auto_ramp":
      return [
        { key: "from", label: "Ramp from", unit: "% FTP" },
        { key: "to", label: "Ramp to", unit: "% FTP" },
      ];
    case "range":
      return [
        { key: "lo", label: "Range low", unit: "% FTP" },
        { key: "hi", label: "Range high", unit: "% FTP" },
      ];
    case "hr":
    case "free":
      return null;
  }
}
// A field bound to a variable shows its name, a ramp's pinned end `auto`; a changed box writes a number, which unbinds
// it (ADR-0008 §2.12).
const str = (n: Num | null, auto = false) =>
  n === null
    ? auto
      ? "auto"
      : ""
    : typeof n === "object"
      ? `$${n.var}`
      : String(n);
/** The form's values for `n`, as the fields show them. */
function valuesOf(n: WorkoutNode): Record<string, string> {
  if (n.type === "repeat") return { label: n.label ?? "", count: str(n.count) };
  const out: Record<string, string> = { label: n.label ?? "" };
  if (n.end.kind === "time" && typeof n.end.s === "number") {
    out.min = String(Math.floor(n.end.s / 60));
    out.sec = String(n.end.s % 60);
  } else if (n.end.kind === "time" && n.end.s !== null) {
    // A bound duration: Minutes shows the name, Seconds is empty; a number in either unbinds it (the name left in
    // Minutes then counts as empty: `nodeFrom`).
    out.min = str(n.end.s);
    out.sec = "";
  }
  const t = n.target as Record<string, unknown>;
  const auto = n.target.kind === "auto_ramp";
  for (const f of powerFields(n.target) ?? [])
    out[f.key] = str(t[f.key] as Num | null, auto);
  return out;
}
/**
 * The node the form's values `v` describe, or why they describe none. A box left as `valuesOf` showed it keeps the
 * node's own value (a null value, shown empty, stays null: ADR-0008's `auto` ends land there). A changed duration is
 * Minutes × 60 + Seconds, neither negative, in whole seconds (0.1 min is 6 s; float noise is rounded away, a fraction
 * of a second is refused).
 */
export function nodeFrom(
  n: WorkoutNode,
  v: Record<string, string>,
): { ok: true; node: WorkoutNode } | { ok: false; why: string } {
  const was = valuesOf(n);
  const changed = (k: string) => (v[k] ?? "") !== (was[k] ?? "");
  const label = !changed("label")
    ? n.label
    : (v.label ?? "").trim() === ""
      ? null
      : v.label!.trim();
  if (n.type === "repeat") {
    if (!changed("count")) return { ok: true, node: { ...n, label } };
    const count = readValue("Count", v.count ?? "");
    if (!count.ok) return count;
    return { ok: true, node: { ...n, label, count: count.value } };
  }
  let end = n.end;
  if (end.kind === "time" && (changed("min") || changed("sec"))) {
    // An empty box beside a filled one counts as 0 (a step whose duration the core holds as none shows both empty). A
    // bound duration's name left in Minutes is empty too: a number in Seconds alone unbinds it (DESIGN §5.7).
    const nameLeft =
      end.s !== null && typeof end.s === "object" && !changed("min");
    const [rawMin, rawSec] = [
      nameLeft ? "" : (v.min ?? "").trim(),
      (v.sec ?? "").trim(),
    ];
    const min =
      rawMin === "" && rawSec !== ""
        ? { ok: true as const, value: 0 }
        : readValue("Minutes", rawMin);
    if (!min.ok) return min;
    const sec =
      rawSec === "" && rawMin !== ""
        ? { ok: true as const, value: 0 }
        : readValue("Seconds", rawSec);
    if (!sec.ok) return sec;
    if (min.value < 0) return { ok: false, why: "Minutes: not below 0" };
    if (sec.value < 0) return { ok: false, why: "Seconds: not below 0" };
    const total = min.value * 60 + sec.value;
    const whole = Math.round(total);
    if (Math.abs(total - whole) > 1e-6)
      return { ok: false, why: "Duration: whole seconds only" };
    end = { kind: "time", s: whole };
  }
  let target = n.target;
  const fields = powerFields(target);
  if (fields) {
    const ramp = target.kind === "ramp" || target.kind === "auto_ramp";
    const t: Record<string, unknown> = { ...target };
    // Which ends are `auto`: an auto ramp's null ends, then each changed end as read. (A plain ramp's null is a value
    // the core holds as none, not `auto`: left as shown, it stays.)
    const pinned =
      target.kind === "auto_ramp" ? { from: target.from, to: target.to } : null;
    const auto = new Set(
      pinned ? (["from", "to"] as const).filter((k) => pinned[k] === null) : [],
    );
    for (const f of fields.filter((f) => changed(f.key))) {
      const r = ramp
        ? readEnd(f.label, v[f.key] ?? "")
        : readValue(f.label, v[f.key] ?? "");
      if (!r.ok) return r;
      t[f.key] = r.value;
      if (r.value === null) auto.add(f.key as "from" | "to");
      else auto.delete(f.key as "from" | "to");
    }
    // A ramp with an `auto` end is an auto ramp, one with two numbers a plain one (ADR-0008 §2.1: the same ramp, one
    // spelling each).
    if (ramp && fields.some((f) => changed(f.key)))
      t.kind = auto.size > 0 ? "auto_ramp" : "ramp";
    target = t as PowerTarget;
  }
  return { ok: true, node: { ...n, label, end, target } };
}

/**
 * The selected node's form: a step's label, duration (a time end) and power (a flat, watts, range or ramp target), a
 * repeat's label and count. Apply (or Enter in a field) commits the changed node as one undo step; what the form does
 * not edit (another end or target, cadence, a repeat's options) is named, and the text edits it.
 */
export function BlockForm({
  node,
  version,
  vals,
  blocked,
  onApply,
  onRefuse,
  refusal,
}: {
  node: WorkoutNode;
  /** The saved state the form shows: any change of it (a commit, undo or redo) shows the node's values afresh. */
  version: unknown;
  /** The core's values of the variables, for the boxes that show a name. */
  vals: Values;
  blocked: string | null;
  /** Commit `next` in place of `node`. */
  onApply: (next: WorkoutNode) => void;
  /** A field that is no number: the form says why, as the core's refusals are said. */
  onRefuse: (why: string) => void;
  /** Why the form's last edit was refused, said under Apply. */
  refusal: ReactNode;
}) {
  const [v, setV] = useState(() => valuesOf(node));
  // A commit, an undo or a redo shows the node's values afresh (values typed and not applied are dropped); a refused
  // edit keeps what was typed. Adjusted while rendering, as React advises for state that follows a prop.
  const [shown, setShown] = useState({ node, version });
  if (shown.node !== node || shown.version !== version) {
    setShown({ node, version });
    setV(valuesOf(node));
  }
  const id = useId();
  // The field's name is its label; its unit is its description.
  const field = (key: string, label: string, unit?: string) => (
    <div key={key} className="editor-field">
      <label htmlFor={`${id}-${key}`}>{label}</label>
      <input
        id={`${id}-${key}`}
        type="text"
        inputMode={key === "label" ? undefined : "decimal"}
        spellCheck={false}
        value={v[key] ?? ""}
        disabled={blocked !== null}
        aria-describedby={unit ? `${id}-${key}-unit` : undefined}
        onChange={(e) => setV({ ...v, [key]: e.target.value })}
      />
      {unit && (
        <span id={`${id}-${key}-unit`} className="editor-unit">
          {unit}
        </span>
      )}
    </div>
  );
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (blocked) return;
    const r = nodeFrom(node, v);
    if (!r.ok) onRefuse(r.why);
    // Nothing changed: no commit, so no empty undo step.
    else if (JSON.stringify(r.node) !== JSON.stringify(node)) onApply(r.node);
  };
  const isRepeat = node.type === "repeat";
  const fields = isRepeat ? null : powerFields(node.target);
  const notes = isRepeat
    ? [
        (node.progression || node.skipLastRest) &&
          "Its progression and !last are edited in Text.",
      ]
    : [
        node.end.kind !== "time" && "Its end is edited in Text.",
        !fields && "Its target is edited in Text.",
        node.cadence && "Its cadence is edited in Text.",
        fields?.some((f) => f.key === "from" || f.key === "to") &&
          "A ramp end can be auto: it takes the power of the block next to it.",
      ];
  // A box that shows a variable says its value, and that a number there changes this node only (ADR-0008 §2.12). Only
  // the boxes that can hold one: a label is words, so a label that starts with "$" is no reference.
  const names = [
    ...new Set(
      Object.entries(valuesOf(node))
        .filter(([key, x]) => key !== "label" && x.startsWith("$"))
        .map(([, x]) => x.slice(1)),
    ),
  ];
  for (const name of names) {
    const val = vals.get(name);
    notes.push(
      `$${name}${val?.value != null ? ` is ${valueText(val.unit, val.value)}` : ""}: a number in its place changes this ${isRepeat ? "repeat" : "step"} only; edit $${name} under Variables to change every use.`,
    );
  }
  return (
    <form
      className="editor-block"
      aria-labelledby="editor-block-h"
      onSubmit={submit}
    >
      <h3 id="editor-block-h">
        {isRepeat ? "Selected repeat" : "Selected step"}
      </h3>
      {field("label", "Label")}
      {isRepeat ? (
        field("count", "Count", "×")
      ) : (
        <>
          {node.end.kind === "time" && (
            <div className="editor-field-pair">
              {field("min", "Minutes", "min")}
              {field("sec", "Seconds", "s")}
            </div>
          )}
          {fields && (
            <div className="editor-field-pair">
              {fields.map((f) => field(f.key, f.label, f.unit))}
            </div>
          )}
        </>
      )}
      {notes.filter(Boolean).map((n) => (
        <p key={n as string} className="workouts-hint">
          {n}
        </p>
      ))}
      <div className="editor-actions">
        <button type="submit" disabled={blocked !== null}>
          Apply
        </button>
      </div>
      <div aria-live="polite">{refusal}</div>
    </form>
  );
}

/** Replace `node` (by id) in `nodes` by `next`: the form's commit. */
export const withNode = (nodes: readonly WorkoutNode[], next: WorkoutNode) =>
  replaceNode(nodes, next.id, [next]);

/**
 * A variable's form (ADR-0008 §2.12), opened from its Variables row: its **Value** (the expression, as the core prints
 * it; the core reads the new one), **Apply** (every use follows, one undo step), **Inline** (each use replaced by its
 * value, the variable deleted, one undo step) and **Delete** (refused while anything uses it).
 */
export function VarForm({
  decl,
  view,
  blocked,
  onApply,
  onInline,
  onDelete,
  refusal,
}: {
  decl: VarDecl;
  /** The core's value and text of it; null while it has given none. */
  view: VarView | null;
  blocked: string | null;
  onApply: (expr: string) => void;
  onInline: () => void;
  onDelete: () => void;
  /** Why the last action was refused, said under the buttons. */
  refusal: ReactNode;
}) {
  const [value, setValue] = useState(view?.expr ?? "");
  const id = useId();
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (blocked) return;
    if (value.trim() !== (view?.expr ?? "")) onApply(value);
  };
  return (
    <form
      id="editor-var-form"
      className="editor-block"
      aria-labelledby={`${id}-h`}
      onSubmit={submit}
    >
      <h4 id={`${id}-h`}>Variable ${decl.name}</h4>
      <div className="editor-field">
        <label htmlFor={`${id}-value`}>Value</label>
        <input
          id={`${id}-value`}
          type="text"
          spellCheck={false}
          value={value}
          disabled={blocked !== null}
          aria-describedby={view ? `${id}-unit` : undefined}
          onChange={(e) => setValue(e.target.value)}
        />
        {view && (
          <span id={`${id}-unit`} className="editor-unit">
            {UNIT_NAME[view.unit]}
          </span>
        )}
      </div>
      <p className="workouts-hint">
        A value can use variables above it: $on / 2, $thr - 10%.
      </p>
      <div className="editor-actions">
        {/* Named with the variable: the outline's toolbar and the step's form have an Apply and a Delete too. */}
        <button
          type="submit"
          aria-label={`Apply $${decl.name}`}
          disabled={blocked !== null}
        >
          Apply
        </button>
        <button
          type="button"
          aria-label={`Inline $${decl.name}`}
          disabled={blocked !== null}
          onClick={onInline}
        >
          Inline
        </button>
        <button
          type="button"
          aria-label={`Delete $${decl.name}`}
          disabled={blocked !== null}
          onClick={onDelete}
        >
          Delete
        </button>
      </div>
      <div aria-live="polite">{refusal}</div>
    </form>
  );
}
