// Variables and auto ramps in the editor model and the outline's words (ADR-0008 §2.5, §2.12, #744), on trees the core
// produced (editorFixture.ts answers only from the core's own answers, crates/crank-core/tests/fixtures/editor.json):
// a variable edit is one undo step through print → parse, and one the core does not read is its problem, for the
// form to say (never a draft error, never a half-applied tree); an edit of a bound value in one block unbinds it there; a used variable is not deleted; Inline is
// one undo step; an AI rewrite keeps references to declared variables and cannot change a declaration.
import { describe, expect, it } from "vitest";
import type { VarView, WorkoutBlock, WorkoutNode } from "../bindings";
import { DRAFTS, editorCommands } from "../views/editorFixture";
import { blockWatts, declText, describe as label, values } from "./labels";
import {
  applied,
  canUndo,
  deleteRefusal,
  load,
  proposal,
  redo,
  rewritten,
  undo,
  unbound,
  usesOf,
  withDeclaration,
} from "./model";
import { nodeFrom } from "./OutlineEdit";

const FTP = 250;
const core = editorCommands();
const parse = (t: string) => core.parse_dsl(t, FTP);
const text = (name: string) => DRAFTS[name]!.text;
/** The core's parse of a draft (it must parse). */
function tree(name: string) {
  const p = parse(text(name));
  if (p.outcome !== "parsed") throw new Error(`${name} parses`);
  return { nodes: p.nodes, vars: p.vars ?? [] };
}
/** A fresh editor on the core's parse of a draft. */
function opened(name: string) {
  const t = tree(name);
  return load(
    { id: "w", name, ftp: FTP, nodes: t.nodes, vars: t.vars },
    text(name),
  );
}
/** The core's values of a draft's declarations (its compiled view's). */
const valuesOf = (name: string) => {
  const d = DRAFTS[name]!;
  if (!("compiled" in d)) throw new Error(`${name} compiles`);
  return values(d.compiled.vars);
};
const find = (nodes: readonly WorkoutNode[], label: string): WorkoutNode => {
  for (const n of nodes) {
    if (n.label === label) return n;
    if (n.type === "repeat") {
      try {
        return find(n.children, label);
      } catch {
        /* not under this repeat */
      }
    }
  }
  throw new Error(`no node ${label}`);
};

describe("outline words (ADR-0008 §2.5, §2.12)", () => {
  const view = (
    name: string,
    unit: VarView["unit"],
    value: number,
    expr: string,
  ): VarView => ({ name, unit, value, expr });
  const vals = values([
    view("thr", "pct", 95, "95%"),
    view("on", "seconds", 240, "4m"),
    view("rest", "seconds", 120, "$on / 2"),
    view("sets", "number", 3, "3"),
  ]);
  const step = (over: Partial<WorkoutNode & { type: "step" }>): WorkoutNode =>
    ({
      type: "step",
      id: "s",
      label: null,
      end: { kind: "time", s: 480 },
      target: { kind: "pct_ftp", value: 50 },
      cadence: null,
      ...over,
    }) as WorkoutNode;

  it("a declaration reads as written, an expression with its value", () => {
    const { vars } = tree("vars-editor");
    expect(vars.map((d) => declText(d, vals))).toEqual([
      "$thr = 95 %",
      "$on = 4:00",
      "$rest = $on / 2 · 2:00",
    ]);
    // Without the core's value an expression shows no number (never 0).
    expect(declText(vars[2]!, values(null))).toBe("$rest = …");
  });
  it("a bound field shows the name with its value", () => {
    expect(
      label(
        step({
          label: "On",
          end: { kind: "time", s: { var: "on" } },
          target: { kind: "pct_ftp", value: { var: "thr" } },
        }),
        vals,
      ),
    ).toBe("On · $on (4:00) · $thr (95 %)");
    expect(
      label(
        {
          type: "repeat",
          id: "r",
          label: null,
          count: { var: "sets" },
          children: [],
          progression: null,
          skipLastRest: null,
        },
        vals,
      ),
    ).toBe("$sets (3) ×");
    // A name the core has given no value for is the name alone.
    expect(
      label(step({ target: { kind: "pct_ftp", value: { var: "x" } } }), vals),
    ).toBe("8:00 · $x");
  });
  it("an auto ramp reads as written: auto, no value (it can differ per occurrence)", () => {
    expect(
      label(
        step({
          label: "Warm-up",
          target: { kind: "auto_ramp", from: null, to: 75 },
        }),
        vals,
      ),
    ).toBe("Warm-up · 8:00 · ramp auto → 75 %");
    expect(
      label(
        step({ target: { kind: "auto_ramp", from: { var: "thr" }, to: null } }),
        vals,
      ),
    ).toBe("8:00 · ramp $thr (95 %) → auto");
    // Today's ramp and range read as before.
    expect(label(step({ target: { kind: "ramp", from: 45, to: 70 } }))).toBe(
      "8:00 · ramp 45–70 %",
    );
  });
  it("the block list writes every block one way, in whole watts, (auto) after a pinned end", () => {
    const b = (over: Partial<WorkoutBlock>): WorkoutBlock => ({
      path: [0],
      iteration: [],
      nodeId: "n",
      startS: 0,
      durS: 480,
      powerFrom: 112.5,
      powerTo: 237.5,
      phase: "warmup",
      durRangeS: null,
      pinnedFrom: false,
      pinnedTo: false,
      ...over,
    });
    expect(blockWatts(b({ pinnedTo: true }))).toBe("113 → 238 W (auto)");
    expect(blockWatts(b({ pinnedFrom: true }))).toBe("113 (auto) → 238 W");
    // A plain ramp as a pinned one (#787: not "112.5–237.5 W" beside "113 → 238 W (auto)").
    expect(blockWatts(b({}))).toBe("113 → 238 W");
    expect(blockWatts(b({ powerFrom: 150, powerTo: 150 }))).toBe("150 W");
    expect(blockWatts(b({ powerFrom: 150.4, powerTo: null }))).toBe("150 W");
    // #793: the ends are compared after rounding, as they are shown.
    expect(blockWatts(b({ powerFrom: 237.4, powerTo: 237.3 }))).toBe("237 W");
    expect(blockWatts(b({ powerFrom: 237.4, powerTo: 237.6 }))).toBe(
      "237 → 238 W",
    );
    expect(blockWatts(b({ powerFrom: null, powerTo: null }))).toBe("");
  });
  it("the core's compile of an auto ramp marks the pinned end", () => {
    const d = DRAFTS["vars-editor"]!;
    if (!("compiled" in d)) throw new Error("compiles");
    expect(blockWatts(d.compiled.blocks[0]!)).toBe("113 → 238 W (auto)");
    expect(label(find(tree("vars-editor").nodes, "Warm-up"))).toBe(
      "Warm-up · 8:00 · ramp 45 % → auto",
    );
    expect(
      label(find(tree("vars-editor").nodes, "On"), valuesOf("vars-editor")),
    ).toBe("On · $on (4:00) · $thr (95 %)");
  });
});

describe("uses and delete (ADR-0008 §2.12)", () => {
  it("a used variable is refused with its uses; an unused one may go", () => {
    const t = tree("vars-editor");
    expect(usesOf(t, "on").decls).toEqual(["rest"]);
    expect(deleteRefusal(t, "on")).toBe(
      "$on is used by 2 blocks and 1 declaration ($rest)",
    );
    expect(deleteRefusal(t, "thr")).toBe("$thr is used by 1 block");
    expect(deleteRefusal(tree("with-vars"), "spare")).toBeNull();
  });
  it("a number written over a bound value unbinds that block only", () => {
    const before = find(tree("with-vars").nodes, "Sweet spot");
    const after = find(tree("with-vars-unbound").nodes, "Sweet spot");
    expect(unbound(before, after)).toEqual(["sst"]);
    expect(unbound(before, before)).toEqual([]);
  });
});

describe("a variable edit (ADR-0008 §2.12)", () => {
  /** The view's variable edit: print, write the declaration, read it back; a read answer is handed in. */
  const edit = (name: string, index: number, v: string, expr: string) => {
    const s = opened(name);
    const printed = core.print_dsl(
      s.saved.vars as never,
      s.saved.nodes as never,
    );
    const t = withDeclaration(printed, index, v, expr);
    const answer = parse(t);
    return {
      s,
      t,
      answer,
      next: answer.outcome === "parsed" ? rewritten(s, t, answer) : null,
    };
  };
  it("changes every use as one undo step, through the core's text", () => {
    const { s, t, next } = edit("vars-editor", 0, "thr", "90%");
    if (!next) throw new Error("the core reads it");
    expect(t).toBe(text("vars-thr-90"));
    expect(next.saved.text).toBe(t);
    expect(next.draft).toBe(t);
    expect(next.problem).toBeNull();
    expect(next.saved.vars).toEqual(tree("vars-thr-90").vars);
    expect(canUndo(next)).toBe(true);
    const back = undo(next);
    expect(back.saved).toBe(s.saved);
    expect(back.past).toHaveLength(0);
    expect(redo(back).saved.text).toBe(t);
  });
  it("a value the core does not read (a type change, a slip) is its problem, for the form to say", () => {
    const type = edit("vars-editor", 0, "thr", "4m");
    expect(type.t).toBe(text("vars-thr-duration"));
    expect(type.next).toBeNull();
    expect(
      type.answer.outcome === "invalid" && type.answer.problem.message,
    ).toBe(
      "'$thr' is a duration (4m); a power target is expected here, e.g. 95% or 250w",
    );
    const slip = edit("vars-editor", 0, "thr", "90 %");
    expect(slip.t).toBe(text("vars-thr-slip"));
    expect(slip.next).toBeNull();
  });
});

describe("Inline (ADR-0008 §2.12)", () => {
  it("replaces each use and deletes the variable as one undo step", () => {
    const s = opened("vars-editor");
    const inl = core.inline_var(
      [...s.saved.vars],
      [...s.saved.nodes],
      "on",
      FTP,
    );
    const printed = core.print_dsl(inl.vars, inl.nodes);
    expect(printed).toBe(text("vars-on-inlined"));
    const back = parse(printed);
    if (back.outcome !== "parsed") throw new Error("reads back");
    const next = applied(s, back.nodes, printed, null, back.vars ?? []);
    expect(next.saved.vars.map((d) => d.name)).toEqual(["thr", "rest"]);
    expect(next.past).toHaveLength(1);
    expect(undo(next).saved).toBe(s.saved);
  });
});

describe("an AI rewrite's proposal (ADR-0008 §2.12)", () => {
  const vars = tree("with-vars").vars;
  const decls = core.print_dsl(vars, []);
  const read = (proposalText: string) =>
    proposal(vars, parse(`${decls}\n\n${proposalText}`));
  it("keeps a reference to a declared variable of the right type", () => {
    expect(decls).toBe(text("with-vars-decls"));
    const r = read('"Sweet spot" 15m $sst');
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    const n = r.nodes[0]!;
    expect(n.type === "step" && n.target).toEqual({
      kind: "pct_ftp",
      value: { var: "sst" },
    });
    // Its change summary gives the value beside the name.
    expect(label(n, valuesOf("with-vars"))).toBe(
      "Sweet spot · 15:00 · $sst (90 %)",
    );
  });
  it("is not offered with an undeclared or wrongly typed reference", () => {
    expect(read('"Sweet spot" 15m $thr')).toEqual({
      ok: false,
      why: "Unknown variable '$thr' — declare it before the first block, e.g. $thr = 95%",
    });
    const wrong = read('"Sweet spot" $sst 90%');
    expect(wrong.ok).toBe(false);
  });
  it("cannot add, remove or change a declaration", () => {
    expect(read('$x = 1m\n"Sweet spot" $x $sst')).toEqual({
      ok: false,
      why: "A suggestion cannot change the variables",
    });
  });
});

describe("the step form's ramp ends (ADR-0008 §2.1)", () => {
  const step: WorkoutNode = {
    type: "step",
    id: "w",
    label: "Warm-up",
    end: { kind: "time", s: 480 },
    target: { kind: "auto_ramp", from: 45, to: null },
    cadence: null,
  };
  const form = { label: "Warm-up", min: "8", sec: "0", from: "45", to: "auto" };
  it("an auto ramp's pinned end shows auto and stays when left as shown", () => {
    expect(nodeFrom(step, form)).toEqual({ ok: true, node: step });
  });
  it("a number in the auto end makes it a plain ramp; auto in a plain ramp's end pins it", () => {
    const plain = nodeFrom(step, { ...form, to: "70" });
    expect(plain).toEqual({
      ok: true,
      node: { ...step, target: { kind: "ramp", from: 45, to: 70 } },
    });
    if (!plain.ok) return;
    expect(nodeFrom(plain.node, { ...form, from: "AUTO", to: "70" })).toEqual({
      ok: true,
      node: { ...step, target: { kind: "auto_ramp", from: null, to: 70 } },
    });
  });
  it("a bound duration is unbound by a number in either box (#787)", () => {
    const bound: WorkoutNode = {
      ...step,
      end: { kind: "time", s: { var: "on" } },
      target: { kind: "pct_ftp", value: { var: "thr" } },
    };
    const shown = { label: "Warm-up", min: "$on", sec: "", value: "$thr" };
    expect(nodeFrom(bound, shown)).toEqual({ ok: true, node: bound });
    // Seconds alone: the name left in Minutes counts as empty.
    expect(nodeFrom(bound, { ...shown, sec: "30" })).toEqual({
      ok: true,
      node: { ...bound, end: { kind: "time", s: 30 } },
    });
    expect(nodeFrom(bound, { ...shown, min: "5" })).toEqual({
      ok: true,
      node: { ...bound, end: { kind: "time", s: 300 } },
    });
    expect(nodeFrom(bound, { ...shown, min: "5", sec: "30" })).toEqual({
      ok: true,
      node: { ...bound, end: { kind: "time", s: 330 } },
    });
    // A name typed into Minutes is no number.
    expect(nodeFrom(bound, { ...shown, min: "$rest" })).toEqual({
      ok: false,
      why: "Minutes: enter a number",
    });
  });
  it("anything else in a ramp end is refused, saying both readings", () => {
    expect(nodeFrom(step, { ...form, to: "soon" })).toEqual({
      ok: false,
      why: "Ramp to: enter a number or auto",
    });
  });
});
