// The core's editor commands (`parse_dsl`, `print_dsl`, `compile_workout`, #111, and `inline_var`, ADR-0008 §2.12) for
// the test backends, answered only
// from the core's own answers: crates/crank-core/tests/fixtures/editor.json, which the `editor_fixture` test checks
// against the core (`just editor-fixture` rewrites it). There is no DSL parser in the app, so a mock cannot parse; it
// looks the draft up, and a draft not in the file is a broken test (a thrown `Error`), never a guessed answer.
//
// Refusals, as the core gives them (crates/crank-core/src):
// - `parse_dsl` answers `invalid` with the problem for a text that does not parse (core.rs `Core::parse_dsl`); its one
//   refusal, `internal` for a span past u32 (dto.rs `DslProblem`), is unreachable from a page and not modelled.
// - `print_dsl` never fails (core.rs `Core::print_dsl`).
// - `compile_workout` refuses a tree the domain cannot compile with `invalid_input` (core.rs `Core::compile_workout`,
//   error.rs `ApiError` and its `From<CompileError>`): the file's `refused`. Its `internal` for a block index past u32
//   (dto.rs `WorkoutBlock`) is unreachable from a page and not modelled.
// - `inline_var` refuses an undeclared name or a tree that does not resolve with `invalid_input` (core.rs
//   `Core::inline_var`); the editor offers Inline only on a declared variable of a parsed tree, so neither is
//   reachable from a page and neither is modelled: such a request is not in the file and throws.
// - Tauri itself rejects an argument that does not deserialise, with a plain string, before the core runs: the bindings
//   type an `f64` as `number | null` (serde writes NaN as null), but a `null` FTP is no `f64` (`parse_dsl`'s `ftp`,
//   `compile_workout`'s `workout.ftp`).
import type {
  ApiError,
  CompiledView,
  DslFix,
  DslHint,
  DslParse,
  DslProblem,
  NodeSpan,
  VarDecl,
  Workout,
  WorkoutNode,
} from "../bindings";
import drafts from "../../../crates/crank-core/tests/fixtures/editor.json";

/**
 * A tree's answers: its declarations, its nodes, its printed text with its nodes' spans in that text (what
 * `workout_get` answers beside it, ADR-0011 §2.3; absent when the printed text does not read back), its compiled view
 * or the compiler's refusal, and with declarations what Inline gives for each (editor_fixture.rs `tree`).
 */
type Tree = {
  vars: VarDecl[];
  nodes: WorkoutNode[];
  printed: string;
  printedSpans?: NodeSpan[];
  inline?: Record<string, { vars: VarDecl[]; nodes: WorkoutNode[] }>;
} & ({ compiled: CompiledView } | { refused: ApiError });
/**
 * One draft text and the core's answers for it: a text that does not parse, or one that does, with its tree's. A tree
 * no text gives (editor_fixture.rs `TREES`, an outline edit the core refuses, #653) has its printed text as `text`,
 * with the problem of parsing that text back.
 */
export type Draft = { text: string; ftp: number } & (
  | { problem: DslProblem }
  | (Tree & { spans: NodeSpan[]; hints: DslHint[] })
  | ({ problem: DslProblem } & Tree)
);
/** The drafts by name (the `DRAFTS` of crates/crank-core/tests/editor_fixture.rs). */
export const DRAFTS = drafts as unknown as Record<string, Draft>;

/** Every node id of a tree, in tree order (the order the fixture numbers them). */
function ids(nodes: readonly WorkoutNode[]): string[] {
  return nodes.flatMap((n) => [
    n.id,
    ...(n.type === "repeat" ? ids(n.children) : []),
  ]);
}
/** A tree's (or declarations') structure without its ids, with sorted keys: equal trees give equal strings. */
function shape(nodes: readonly (WorkoutNode | VarDecl)[]): string {
  return JSON.stringify(nodes, (key, value: unknown) => {
    if (key === "id") return undefined;
    if (value && typeof value === "object" && !Array.isArray(value)) {
      const o = value as Record<string, unknown>;
      return Object.fromEntries(
        Object.keys(o)
          .sort()
          .map((k) => [k, o[k]]),
      );
    }
    return value;
  });
}
/** Replace every id of `nodes` with the next one of `next`. */
function reId(
  nodes: readonly WorkoutNode[],
  next: () => string,
): WorkoutNode[] {
  return nodes.map((n) =>
    n.type === "repeat"
      ? { ...n, id: next(), children: reId(n.children, next) }
      : { ...n, id: next() },
  );
}
const parsed = (d: Draft) => ("nodes" in d ? d : null);
/** The draft whose tree is `nodes` with declarations `vars` (and whose FTP is `ftp`, when given). */
function byTree(
  nodes: readonly WorkoutNode[],
  vars: readonly VarDecl[],
  ftp?: number,
) {
  const s = shape(nodes) + shape(vars);
  const d = Object.values(DRAFTS)
    .map(parsed)
    .find(
      (p) =>
        p &&
        shape(p.nodes) + shape(p.vars) === s &&
        (ftp === undefined || p.ftp === ftp),
    );
  if (!d)
    throw new Error(
      `fixture: no draft of editor.json has this tree (add its text to editor_fixture.rs): ${s}`,
    );
  return d;
}

/**
 * The spans `workout_get` answers for a stored tree: its printed text's, as ADR-0011 §2.3 says (library.rs `Library::detail`).
 */
export function printedSpans(
  nodes: readonly WorkoutNode[],
  vars: readonly VarDecl[],
): NodeSpan[] {
  const d = byTree(nodes, vars);
  if (d.printedSpans === undefined)
    throw new Error(
      `fixture: the printed text ${JSON.stringify(d.printed)} does not read back`,
    );
  return d.printedSpans;
}

/**
 * The core's editor commands, with a fresh `dsl-<n>` id per parsed node as the core gives (core.rs `Core::parse_dsl`):
 * the text's nodes first, then each checked fix's tree in order (ADR-0011 §2.5, the check parses share the id source).
 */
export function editorCommands() {
  let n = 0;
  const fresh = () => `dsl-${++n}`;
  const freshFix = (f: DslFix): DslFix => ({
    ...f,
    result: { ...f.result, nodes: reId(f.result.nodes, fresh) },
  });
  return {
    parse_dsl(text: string, ftp: number | null): DslParse {
      if (ftp === null)
        throw "invalid args `ftp` for command `parse_dsl`: invalid type: null, expected f64";
      const d = Object.values(DRAFTS).find(
        (x) => x.text === text && x.ftp === ftp,
      );
      if (!d)
        throw new Error(
          `fixture: ${JSON.stringify(text)} at ${ftp} W is not in editor.json (add it to editor_fixture.rs)`,
        );
      if ("problem" in d)
        return {
          outcome: "invalid",
          problem: { ...d.problem, fixes: d.problem.fixes.map(freshFix) },
        };
      const nodes = reId(d.nodes, fresh);
      return {
        outcome: "parsed",
        nodes,
        vars: d.vars,
        spans: d.spans,
        hints: d.hints.map((h) => ({ ...h, fixes: h.fixes.map(freshFix) })),
      };
    },
    print_dsl(vars: VarDecl[], nodes: WorkoutNode[]): string {
      return byTree(nodes, vars).printed;
    },
    inline_var(
      vars: VarDecl[],
      nodes: WorkoutNode[],
      name: string,
      ftp: number | null,
    ): { vars: VarDecl[]; nodes: WorkoutNode[] } {
      if (ftp === null)
        throw "invalid args `ftp` for command `inline_var`: invalid type: null, expected f64";
      const d = byTree(nodes, vars);
      const t = "inline" in d ? d.inline?.[name] : undefined;
      if (!t)
        throw new Error(
          `fixture: Inline of $${name} is not in editor.json (declare it in a draft of editor_fixture.rs)`,
        );
      // Inline keeps every node (core.rs `Core::inline_var`): the file's ids, in tree order, are the request's.
      const ours = ids(nodes);
      let i = 0;
      return { vars: t.vars, nodes: reId(t.nodes, () => ours[i++]!) };
    },
    compile_workout(workout: Workout): CompiledView {
      if (workout.ftp === null)
        throw "invalid args `workout` for command `compile_workout`: invalid type: null, expected f64";
      const d = byTree(workout.nodes, workout.vars ?? [], workout.ftp);
      if ("refused" in d) throw d.refused;
      // The file's compiled view names the file's ids; give it the request's.
      const theirs = ids(d.nodes);
      const ours = ids(workout.nodes);
      const map = new Map(theirs.map((id, i) => [id, ours[i]]));
      const to = (id: string) => map.get(id) ?? id;
      return {
        ...d.compiled,
        blocks: d.compiled.blocks.map((b) => ({ ...b, nodeId: to(b.nodeId) })),
        issues: d.compiled.issues.map((i) => ({
          ...i,
          nodeId: i.nodeId === null ? null : to(i.nodeId),
        })),
      };
    },
  };
}
