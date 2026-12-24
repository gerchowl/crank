// The workout editor's model (DESIGN §5.7, #111; fixes §10 defect #9): pure functions over one state that the three
// views (profile, outline, text) render, so every edit, undo and redo goes through here and is unit-tested. It holds
// no I/O: the DSL parser and printer are the core's (`parse_dsl`, `print_dsl`, docs/DSL.md); the view calls them and
// hands their answer in (`typed`, `parsed`, `applied`). Port of design/prototype/src/editor/model.ts.
//
// - The saved state is the workout tree plus the text it was committed with; the text view's `draft` may run ahead
//   of it. A draft that does not parse leaves the saved state untouched and carries the core's problem (no partial
//   commit).
// - History holds saved states only: undo and redo restore a tree with its text, so they need no printer.
// - Undo groups (DESIGN §5.7): the text commits of one burst of typing are one undo step. A burst ends at a pause of
//   `GROUP_MS` between two keystrokes, or at any other commit, undo or redo; a tree op is a group of its own. The
//   history keeps the last `HISTORY_LIMIT` steps and drops the oldest past it. Both numbers are prosemirror-history's
//   defaults (`newGroupDelay`, `depth`), the convention text editors follow; time is handed in, so the model stays pure.
// - The selection is a node id. It survives a commit, undo or redo while that id is in the tree; a text commit gives
//   every node a fresh id (the core's parser), so the selection follows its path there (docs/DSL.md, "Tree-helper
//   ownership"); otherwise an undo or redo selects the node the restored state was left with (each step records its
//   selection), else it collapses to null.
// - `lock` is the AI rewrite's (#112): while it is set every edit, undo, redo and selection change is refused.
// - Variables (ADR-0008 §2.12): a variable edit, Inline and a variable's delete are structural edits through the core
//   (`rewritten`, `applied`); this module knows where a name is used and never evaluates an expression (§2.8).
import type {
  DslParse,
  DslProblem,
  Expr,
  Num,
  PowerTarget,
  VarDecl,
  Workout,
  WorkoutNode,
} from "../bindings";

/** A pending AI rewrite (#112 owns its contents): while one is set the editor refuses every edit. */
/** A pause this long (ms) between two keystrokes ends an undo group (prosemirror-history's `newGroupDelay`). */
export const GROUP_MS = 500;
/** The most undo steps kept; past it the oldest is dropped (prosemirror-history's `depth`). */
export const HISTORY_LIMIT = 100;

/** The burst of typing in progress: when its last keystroke was, and whether it has its undo step already. */
export interface Typing {
  readonly at: number;
  readonly open: boolean;
}

export interface Lock {
  readonly kind: "pending" | "diff";
}

/**
 * One saved state of the workout: its tree, its declarations (ADR-0008 §2.6: used or not, they are kept) and the text
 * it was committed with.
 */
export interface Saved {
  readonly nodes: readonly WorkoutNode[];
  readonly vars: readonly VarDecl[];
  readonly text: string;
}

export interface EditorState {
  /** The workout's identity and reference FTP; its `nodes` and `vars` are `saved`'s. */
  readonly workout: Omit<Workout, "nodes" | "vars">;
  readonly saved: Saved;
  /** The text view's content: `saved.text`, or a draft typed since. */
  readonly draft: string;
  /** Why the draft does not parse; null while it does or is not yet parsed. */
  readonly problem: DslProblem | null;
  /** The selected node's id. */
  readonly selection: string | null;
  readonly past: readonly Saved[];
  readonly future: readonly Saved[];
  /**
   * The selection each step of `past` and `future` was left with, index for index: undo or redo selects it again when
   * the selection does not survive the step (undoing a Delete selects the restored node).
   */
  readonly leftPast: readonly (string | null)[];
  readonly leftFuture: readonly (string | null)[];
  /** The typing burst whose commits share one undo step; null after any other commit, undo or redo. */
  readonly typing: Typing | null;
  readonly lock: Lock | null;
}

/** A path of child indices from the root list to a node. */
export type Path = readonly number[];

export function load(workout: Workout, text: string): EditorState {
  const { nodes, vars = [], ...rest } = workout;
  return {
    workout: rest,
    saved: { nodes, vars, text },
    draft: text,
    problem: null,
    selection: null,
    past: [],
    future: [],
    leftPast: [],
    leftFuture: [],
    typing: null,
    lock: null,
  };
}

/** The workout as saved, for compiling and riding. */
export const savedWorkout = (s: EditorState): Workout => ({
  ...s.workout,
  nodes: [...s.saved.nodes],
  vars: [...s.saved.vars],
});
export const canUndo = (s: EditorState) => !s.lock && s.past.length > 0;
export const canRedo = (s: EditorState) => !s.lock && s.future.length > 0;

// ---- tree ops (pure; ids of untouched nodes are kept) ------------------------------------------------------------

/** The path of the node with `id`, or null. */
export function pathOf(nodes: readonly WorkoutNode[], id: string): Path | null {
  for (const [i, n] of nodes.entries()) {
    if (n.id === id) return [i];
    if (n.type === "repeat") {
      const p = pathOf(n.children, id);
      if (p) return [i, ...p];
    }
  }
  return null;
}
/** The node at `path`, or null. */
export function nodeAt(
  nodes: readonly WorkoutNode[],
  path: Path,
): WorkoutNode | null {
  const [i, ...rest] = path;
  const n = i === undefined ? undefined : nodes[i];
  if (!n) return null;
  if (rest.length === 0) return n;
  return n.type === "repeat" ? nodeAt(n.children, rest) : null;
}
const has = (nodes: readonly WorkoutNode[], id: string | null) =>
  id !== null && pathOf(nodes, id) !== null;

/** Replace the list that holds `id` by `edit(list, index)`; the tree is unchanged when `id` is not in it. */
function editAround(
  nodes: readonly WorkoutNode[],
  id: string,
  edit: (list: readonly WorkoutNode[], i: number) => WorkoutNode[],
): WorkoutNode[] {
  const i = nodes.findIndex((n) => n.id === id);
  if (i >= 0) return edit(nodes, i);
  return nodes.map((n) =>
    n.type === "repeat" && has(n.children, id)
      ? { ...n, children: editAround(n.children, id, edit) }
      : n,
  );
}
/** Remove the node with `id` (and its subtree). */
export const removeNode = (nodes: readonly WorkoutNode[], id: string) =>
  editAround(nodes, id, (l, i) => [...l.slice(0, i), ...l.slice(i + 1)]);
/** Replace the node with `id` by `by` (an AI rewrite's proposal keeps the ids it was given). */
export const replaceNode = (
  nodes: readonly WorkoutNode[],
  id: string,
  by: readonly WorkoutNode[],
) =>
  editAround(nodes, id, (l, i) => [...l.slice(0, i), ...by, ...l.slice(i + 1)]);
/** Insert `node` right after the node with `id`, or at the end when `id` is null. */
export const insertAfter = (
  nodes: readonly WorkoutNode[],
  id: string | null,
  node: WorkoutNode,
) =>
  id === null
    ? [...nodes, node]
    : editAround(nodes, id, (l, i) => [
        ...l.slice(0, i + 1),
        node,
        ...l.slice(i + 1),
      ]);
/** Wrap the node with `id` in a new repeat of `count` with the fresh id `repeatId`; the node keeps its id. */
export const wrapNode = (
  nodes: readonly WorkoutNode[],
  id: string,
  count: number,
  repeatId: string,
) =>
  editAround(nodes, id, (l, i) => [
    ...l.slice(0, i),
    {
      type: "repeat",
      id: repeatId,
      label: null,
      count,
      children: [l[i]!],
      progression: null,
      skipLastRest: null,
      // A fixed count; the core writes `until` on every repeat (ADR-0010 §2.3).
      until: null,
    },
    ...l.slice(i + 1),
  ]);

/** Move the node with `id` one place earlier (`by` -1) or later (+1) among its siblings; past either end, unchanged. */
export const moveNode = (
  nodes: readonly WorkoutNode[],
  id: string,
  by: -1 | 1,
) =>
  editAround(nodes, id, (l, i) => {
    const j = i + by;
    if (j < 0 || j >= l.length) return [...l];
    const out = [...l];
    [out[i], out[j]] = [out[j]!, out[i]!];
    return out;
  });
/** Replace the repeat with `id` by its children (they keep their ids); any other node is left as it is. */
export const unwrapNode = (nodes: readonly WorkoutNode[], id: string) =>
  editAround(nodes, id, (l, i) => {
    const n = l[i]!;
    return n.type === "repeat"
      ? [...l.slice(0, i), ...n.children, ...l.slice(i + 1)]
      : [...l];
  });
/** A deep copy of `node` with a fresh id from `fresh` for it and every node under it, in tree order. */
export function copyNode(node: WorkoutNode, fresh: () => string): WorkoutNode {
  return node.type === "repeat"
    ? {
        ...node,
        id: fresh(),
        children: node.children.map((c) => copyNode(c, fresh)),
      }
    : { ...node, id: fresh() };
}
/** Where the node with `id` sits among its siblings: its index and their count; null when it is not in the tree. */
export function siblingsOf(
  nodes: readonly WorkoutNode[],
  id: string,
): { index: number; count: number } | null {
  const path = pathOf(nodes, id);
  if (!path) return null;
  const parent = path.length === 1 ? null : nodeAt(nodes, path.slice(0, -1));
  const list =
    parent === null ? nodes : parent.type === "repeat" ? parent.children : [];
  return { index: path.at(-1)!, count: list.length };
}
/** The tree in reading order (a repeat before its children), each node with its depth (0 = top level). */
export function flatten(
  nodes: readonly WorkoutNode[],
  depth = 0,
): { node: WorkoutNode; depth: number }[] {
  return nodes.flatMap((node) => [
    { node, depth },
    ...(node.type === "repeat" ? flatten(node.children, depth + 1) : []),
  ]);
}
/**
 * What is selected once the node with `id` is removed: the next row in reading order past its subtree, else the row
 * before it, else nothing.
 */
export function afterRemoval(
  nodes: readonly WorkoutNode[],
  id: string,
): string | null {
  const rows = flatten(nodes);
  const at = rows.findIndex((r) => r.node.id === id);
  if (at < 0) return null;
  const depth = rows[at]!.depth;
  const next = rows.slice(at + 1).find((r) => r.depth <= depth);
  return next?.node.id ?? rows[at - 1]?.node.id ?? null;
}

// ---- editor transitions -------------------------------------------------------------------------------------------

/**
 * Commit `nodes` with `text` as the new saved state and clear redo. Unless `grouped` (a later commit of the same typing
 * burst, whose undo step exists), the old state becomes one more undo step, the oldest dropped past `HISTORY_LIMIT`.
 */
function commit(
  s: EditorState,
  nodes: readonly WorkoutNode[],
  vars: readonly VarDecl[],
  text: string,
  selection: string | null,
  grouped: boolean,
): EditorState {
  return {
    ...s,
    saved: { nodes, vars, text },
    draft: text,
    problem: null,
    selection: has(nodes, selection) ? selection : null,
    past: grouped ? s.past : [...s.past, s.saved].slice(-HISTORY_LIMIT),
    future: [],
    leftPast: grouped
      ? s.leftPast
      : [...s.leftPast, s.selection].slice(-HISTORY_LIMIT),
    leftFuture: [],
  };
}

/**
 * The rider typed `text` at time `at` (ms, any monotonic clock): the draft follows at once; its parse answer arrives
 * with `parsed`. A keystroke within `GROUP_MS` of the previous one continues the burst, else it starts a new one.
 */
export function typed(s: EditorState, text: string, at: number): EditorState {
  if (s.lock) return s;
  const open =
    s.typing !== null && at - s.typing.at < GROUP_MS && s.typing.open;
  return { ...s, draft: text, typing: { at, open } };
}

/**
 * The core's answer for parsing `text`. An answer for a text that is no longer the draft is stale and dropped; an
 * invalid one keeps the saved state and shows the problem; a parsed one is committed with the draft as its text, the
 * selection following its path, into the typing burst's undo step. A text equal to the saved one commits nothing
 * (the tree is the same).
 */
export function parsed(
  s: EditorState,
  text: string,
  answer: DslParse,
): EditorState {
  if (s.lock || text !== s.draft) return s;
  if (answer.outcome === "invalid") return { ...s, problem: answer.problem };
  if (text === s.saved.text) return { ...s, problem: null };
  const at = s.selection === null ? null : pathOf(s.saved.nodes, s.selection);
  const follow = at === null ? null : (nodeAt(answer.nodes, at)?.id ?? null);
  const grouped = s.typing?.open ?? false;
  const next = commit(
    s,
    answer.nodes,
    answer.vars ?? [],
    text,
    follow,
    grouped,
  );
  return { ...next, typing: s.typing && { ...s.typing, open: true } };
}

/**
 * A tree op's result `nodes` with the core's canonical `text` for it (`print_dsl`), committed as one undo step, with
 * `selection` selected (the edited node; by default the selection stays). A tree op edits blocks only, so the
 * declarations are the saved ones (used or not, ADR-0008 §2.6), unless the text the core read back gives its own.
 */
export function applied(
  s: EditorState,
  nodes: readonly WorkoutNode[],
  text: string,
  selection: string | null = s.selection,
  vars: readonly VarDecl[] = s.saved.vars,
): EditorState {
  if (s.lock) return s;
  return { ...commit(s, nodes, vars, text, selection, false), typing: null };
}

export function select(s: EditorState, id: string | null): EditorState {
  if (s.lock) return s;
  return { ...s, selection: id === null || has(s.saved.nodes, id) ? id : null };
}

/**
 * Back to the previous saved state; a draft that does not parse is dropped with the state it was typed over. The
 * selection stays while its node exists there, else it is the one that state was left with (if it exists), else none.
 */
export function undo(s: EditorState): EditorState {
  const prev = s.past.at(-1);
  if (s.lock || !prev) return s;
  return {
    ...restore(s, prev, s.leftPast.at(-1) ?? null),
    past: s.past.slice(0, -1),
    future: [s.saved, ...s.future],
    leftPast: s.leftPast.slice(0, -1),
    leftFuture: [s.selection, ...s.leftFuture],
  };
}
export function redo(s: EditorState): EditorState {
  const next = s.future[0];
  if (s.lock || !next) return s;
  return {
    ...restore(s, next, s.leftFuture[0] ?? null),
    past: [...s.past, s.saved],
    future: s.future.slice(1),
    leftPast: [...s.leftPast, s.selection],
    leftFuture: s.leftFuture.slice(1),
  };
}
function restore(s: EditorState, to: Saved, left: string | null): EditorState {
  return {
    ...s,
    saved: to,
    draft: to.text,
    problem: null,
    selection: has(to.nodes, s.selection)
      ? s.selection
      : has(to.nodes, left)
        ? left
        : null,
    typing: null,
  };
}

/** Set or clear the AI rewrite's lock (#112). */
export const setLock = (s: EditorState, lock: Lock | null): EditorState => ({
  ...s,
  lock,
});

// ---- variables (ADR-0008 §2.12) ------------------------------------------------------------------------------------

const ref = (n: Num | null | undefined): string[] =>
  n !== null && n !== undefined && typeof n === "object" ? [n.var] : [];
function targetNums(t: PowerTarget): (Num | null)[] {
  switch (t.kind) {
    case "pct_ftp":
    case "watts":
      return [t.value];
    case "range":
      return [t.lo, t.hi];
    case "ramp":
    case "auto_ramp":
      return [t.from, t.to];
    case "hr":
    case "free":
      return [];
  }
}
/** The names a node's own fields use (a repeat's count and progression, not its children's), each once, in order. */
export function namesIn(n: WorkoutNode): string[] {
  const nums: (Num | null)[] =
    n.type === "repeat"
      ? [
          n.count,
          n.progression?.wattsPerRep ?? null,
          n.progression?.pctPerRep ?? null,
        ]
      : [
          ...(n.end.kind === "time"
            ? [n.end.s]
            : n.end.kind === "hr_recovery"
              ? [n.end.minS, n.end.maxS]
              : []),
          ...targetNums(n.target),
        ];
  return [...new Set(nums.flatMap(ref))];
}
/** The names an expression uses. */
export function exprNames(e: Expr): string[] {
  switch (e.kind) {
    case "lit":
      return [];
    case "var":
      return [e.name];
    case "neg":
      return exprNames(e.expr);
    case "bin":
      return [...exprNames(e.l), ...exprNames(e.r)];
  }
}
/** Where `name` is used (ADR-0008 §2.12): the nodes whose own fields refer to it, and the declarations that do. */
export function usesOf(
  saved: Pick<Saved, "nodes" | "vars">,
  name: string,
): { nodes: string[]; decls: string[] } {
  return {
    nodes: flatten(saved.nodes)
      .filter((r) => namesIn(r.node).includes(name))
      .map((r) => r.node.id),
    decls: saved.vars
      .filter((d) => exprNames(d.expr).includes(name))
      .map((d) => d.name),
  };
}
const counted = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;
/**
 * Why deleting the variable `name` is refused, with its uses ("$on is used by 2 blocks and 1 declaration ($rest)");
 * null while nothing uses it, when it may be deleted (an unused variable is allowed and kept, ADR-0008 §2.6).
 */
export function deleteRefusal(
  saved: Pick<Saved, "nodes" | "vars">,
  name: string,
): string | null {
  const { nodes, decls } = usesOf(saved, name);
  if (nodes.length === 0 && decls.length === 0) return null;
  const parts = [
    nodes.length > 0 ? counted(nodes.length, "block") : null,
    decls.length > 0
      ? `${counted(decls.length, "declaration")} (${decls.map((d) => `$${d}`).join(", ")})`
      : null,
  ].filter((p) => p !== null);
  return `$${name} is used by ${parts.join(" and ")}`;
}
/**
 * The names `before` uses that `after`, the same node edited in one block, no longer does: an edit of a bound value
 * writes a number into that block only and unbinds it (ADR-0008 §2.12, "no longer uses $thr").
 */
export const unbound = (before: WorkoutNode, after: WorkoutNode): string[] =>
  namesIn(before).filter((n) => !namesIn(after).includes(n));
/**
 * The text of a variable edit (ADR-0008 §2.12): the canonical text `printed` (`print_dsl`: the declarations first, one
 * per line) with declaration `index` written as `$name = expr`. The core reads it back; the app never evaluates `expr`.
 */
export function withDeclaration(
  printed: string,
  index: number,
  name: string,
  expr: string,
): string {
  const lines = printed.split("\n");
  lines[index] = `$${name} = ${expr}`;
  return lines.join("\n");
}

/**
 * A structural edit's text as the core read it (`parse_dsl`; ADR-0008 §2.12, a variable edit), committed with that text
 * as one undo step, the selection following its path. A text the core refuses never gets here: the form that wrote it
 * says why and nothing changes (DESIGN §5.7), so it is never a draft error that would hold the outline.
 */
export function rewritten(
  s: EditorState,
  text: string,
  answer: Extract<DslParse, { outcome: "parsed" }>,
): EditorState {
  if (s.lock) return s;
  const at = s.selection === null ? null : pathOf(s.saved.nodes, s.selection);
  const follow = at === null ? null : (nodeAt(answer.nodes, at)?.id ?? null);
  return applied(s, answer.nodes, text, follow, answer.vars ?? []);
}

/**
 * Whether an AI rewrite's proposal for the selection may be offered (ADR-0008 §2.12; #112 shows it): `answer` is the
 * core's reading of the workout's declarations (`print_dsl` of them alone), a blank line and the proposal's text. A
 * reference to a declared variable of the right type is kept (the parser checks it); an undeclared or wrongly typed
 * one is the parser's problem; a proposal that adds, removes or changes a declaration is refused, since the rewrite
 * changes the selected node only. The nodes are the proposal's, references kept.
 */
export function proposal(
  vars: readonly VarDecl[],
  answer: DslParse,
): { ok: true; nodes: WorkoutNode[] } | { ok: false; why: string } {
  if (answer.outcome === "invalid")
    return { ok: false, why: answer.problem.message };
  if (JSON.stringify(answer.vars ?? []) !== JSON.stringify(vars))
    return { ok: false, why: "A suggestion cannot change the variables" };
  return { ok: true, nodes: answer.nodes };
}
