// The workout editor (DESIGN §5.7, §16.3 as amended for direction A; #111, #110): a state of the Workouts place, opened
// by New workout, by Edit on one of the rider's workouts, or by "Duplicate & edit" on any (a built-in is read-only, so
// it is always a copy). Three views of one model (./model.ts): the profile, the outline and the text, plus the compiled
// summary. Every edit goes through the model; the core parses (`parse_dsl`) and compiles (`compile_workout`). Undo and
// redo span all three views, by button or Cmd/Ctrl+Z and Shift+Cmd/Ctrl+Z while focus is inside the editor (§5.9's one
// exception). Save stores the workout in the library (`workout_save`), Save as new stores a second one; Ride this rides
// the stored workout by its id (#643: no draft riding), so unsaved changes are asked about first, as leaving is.
// Variables (ADR-0008 §2.12) are the outline's first rows; editing one, Inline and Delete are structural edits through
// the core, and the values shown beside the names are the core's (`CompiledView.vars`).
import { ArrowLeft, CopyPlus, Play, Redo2, Save, Undo2 } from "lucide-react";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from "react";
import { api } from "../api";
import {
  commands,
  type ApiError,
  type CompiledView,
  type VarDecl,
  type WorkoutNode,
} from "../bindings";
import { TextView } from "./TextView";
import { setLeaveGuard } from "../router";
import { Dialog } from "../shell/Dialog";
import { windowClose } from "./windowClose";
import { ErrorLine, Profile, Summary } from "../views/Workouts";
import {
  applied,
  canRedo,
  canUndo,
  flatten,
  load,
  nodeAt,
  pathOf,
  parsed,
  redo,
  rewritten,
  select,
  typed,
  undo,
  unbound,
  withDeclaration,
  deleteRefusal,
  type EditorState,
  type Saved,
} from "./model";
import { NO_VALUES, declText, describe, values, type Values } from "./labels";
import {
  BlockForm,
  OutlineToolbar,
  VarForm,
  outlineActions,
  withNode,
  type OutlineChange,
} from "./OutlineEdit";
import "./editor.css";

const icon = { size: 16, strokeWidth: 1.5, "aria-hidden": true } as const;

/** The clock keystrokes are timed by for undo groups (model.ts `GROUP_MS`); tests set it to step past or within one. */
export const typingClock = { now: () => performance.now() };
/**
 * The outline: the tree as one single-select listbox (WAI-ARIA APG, selection follows focus, as the library), a row
 * per node indented by its depth; a row is as tall as its words need, so a long label wraps and is never cut.
 */
function Outline({
  nodes,
  selection,
  vals,
  onSelect,
}: {
  nodes: readonly WorkoutNode[];
  selection: string | null;
  vals: Values;
  onSelect: (id: string) => void;
}) {
  const rows = flatten(nodes);
  const refs = useRef(new Map<string, HTMLLIElement>());
  const stop = rows.some((r) => r.node.id === selection)
    ? selection
    : (rows[0]?.node.id ?? null);
  const onKey = (e: KeyboardEvent<HTMLUListElement>) => {
    const at = rows.findIndex((r) => r.node.id === stop);
    const to =
      e.key === "ArrowDown"
        ? Math.min(at + 1, rows.length - 1)
        : e.key === "ArrowUp"
          ? Math.max(at - 1, 0)
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? rows.length - 1
              : null;
    if (to === null || !rows[to]) return;
    e.preventDefault();
    const id = rows[to].node.id;
    refs.current.get(id)?.focus();
    onSelect(id);
  };
  return (
    <ul
      id="editor-outline"
      role="listbox"
      aria-label="Outline"
      className="editor-outline"
      onKeyDown={onKey}
    >
      {rows.map(({ node, depth }) => (
        <li
          key={node.id}
          ref={(el) => {
            if (el) refs.current.set(node.id, el);
            else refs.current.delete(node.id);
          }}
          role="option"
          aria-selected={selection === node.id}
          tabIndex={stop === node.id ? 0 : -1}
          data-depth={Math.min(depth, 2)}
          onClick={() => onSelect(node.id)}
          // Selection follows focus (APG): Tab into the outline selects the row it lands on.
          onFocus={() => selection !== node.id && onSelect(node.id)}
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              onSelect(node.id);
            }
          }}
        >
          {depth > 0 && <span className="sr-only">in the repeat above, </span>}
          {describe(node, vals)}
        </li>
      ))}
    </ul>
  );
}

/** An outline edit refused (#653): the core's message (no full stop of its own), or a box that holds no number. */
function Refused({ why }: { why: string }) {
  return (
    <p
      id="editor-outline-refused"
      className="editor-problem"
      data-state="error"
    >
      <span data-state-label>⚠</span> {why}. Nothing was changed.
    </p>
  );
}

/** An outline edit's result worth saying (ADR-0008 §2.12: "This step no longer uses $thr."). */
function Done({ what }: { what: string }) {
  return (
    <p id="editor-outline-done" className="workouts-hint">
      {what}
    </p>
  );
}

/**
 * The Variables rows (ADR-0008 §2.12), the outline's first rows: one per declaration ("$thr = 95 %"), as one
 * single-select listbox like the outline (selection follows focus, ↑ / ↓ / Home / End); the picked variable's form
 * sits under the list. A row is as tall as its words need, so a long expression wraps and is never cut.
 */
function Variables({
  vars,
  vals,
  open,
  onOpen,
  children,
}: {
  vars: readonly VarDecl[];
  vals: Values;
  open: string | null;
  onOpen: (name: string) => void;
  children: ReactNode;
}) {
  const refs = useRef(new Map<string, HTMLLIElement>());
  const names = vars.map((d) => d.name);
  const stop = open !== null && names.includes(open) ? open : names[0];
  const onKey = (e: KeyboardEvent<HTMLUListElement>) => {
    const at = names.indexOf(stop ?? "");
    const to =
      e.key === "ArrowDown"
        ? Math.min(at + 1, names.length - 1)
        : e.key === "ArrowUp"
          ? Math.max(at - 1, 0)
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? names.length - 1
              : null;
    const name = to === null ? undefined : names[to];
    if (name === undefined) return;
    e.preventDefault();
    refs.current.get(name)?.focus();
    onOpen(name);
  };
  return (
    <section className="editor-vars" aria-labelledby="editor-vars-h">
      <h3 id="editor-vars-h">Variables</h3>
      <ul
        role="listbox"
        aria-labelledby="editor-vars-h"
        className="editor-outline"
        onKeyDown={onKey}
      >
        {vars.map((d) => (
          <li
            key={d.name}
            ref={(el) => {
              if (el) refs.current.set(d.name, el);
              else refs.current.delete(d.name);
            }}
            role="option"
            aria-selected={open === d.name}
            tabIndex={stop === d.name ? 0 : -1}
            onClick={() => onOpen(d.name)}
            onFocus={() => open !== d.name && onOpen(d.name)}
            onKeyDown={(e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                onOpen(d.name);
              }
            }}
          >
            {declText(d, vals)}
          </li>
        ))}
      </ul>
      {children}
    </section>
  );
}

/** Every node id under (and including) the selected one: the profile marks all their blocks. */
function subtree(
  nodes: readonly WorkoutNode[],
  id: string | null,
): Set<string> {
  const out = new Set<string>();
  const walk = (ns: readonly WorkoutNode[], inside: boolean) => {
    for (const n of ns) {
      const here = inside || n.id === id;
      if (here) out.add(n.id);
      if (n.type === "repeat") walk(n.children, here);
    }
  };
  if (id !== null) walk(nodes, false);
  return out;
}

/** 1-based line and column of a UTF-16 offset, as the core reports it (docs/DSL.md "Errors"). */
export function lineColumn(text: string, offset: number) {
  const before = text.slice(0, offset).split("\n");
  return { line: before.length, column: (before.at(-1)?.length ?? 0) + 1 };
}

/**
 * The problem's line, split around its span (`DslProblem` offset and length, UTF-16) so the view can mark it: a
 * textarea cannot style a range of its own text. A span that runs past its line is cut at the line's end; an empty
 * one (a token missing at the end) marks nothing.
 */
export function problemLine(text: string, offset: number, length: number) {
  const start = text.lastIndexOf("\n", offset - 1) + 1;
  const nl = text.indexOf("\n", offset);
  const end = nl === -1 ? text.length : nl;
  const to = Math.min(offset + length, end);
  return {
    ...lineColumn(text, offset),
    before: text.slice(start, offset),
    span: text.slice(offset, to),
    after: text.slice(to, end),
  };
}

/** What the editor opens (DESIGN §5.7): one of the rider's workouts to edit, or a draft that Save stores as new. */
export interface EditorStart {
  /** The rider's stored workout this edits; null for a copy or a new workout. */
  id: string | null;
  name: string;
  /** Reference FTP, W. */
  ftp: number | null;
  nodes: WorkoutNode[];
  /** The declarations of `nodes`, used or not (ADR-0008 §2.6). */
  vars: VarDecl[];
  /** The canonical text of `vars` and `nodes`. */
  dsl: string;
  /** The compiled view of `nodes`; null for a new workout, which the editor compiles on opening. */
  compiled: CompiledView | null;
}

/** The library's version of what is open: what Save compares with, and what Ride this rides. */
interface Stored {
  /** Its id; null until the first Save. */
  id: string | null;
  name: string;
  saved: Saved;
}

/** Where an outline edit's refusal or result is said: under the toolbar, a block's form or a variable's form. */
type At = "toolbar" | "form" | "var";

/** An open question about unsaved changes: before leaving the editor (`then` is the rail's way out) or riding. */
type Ask = { why: "leave"; then?: () => void } | { why: "ride" };

export function WorkoutEditor({
  start,
  onBack,
  onRide,
  loading,
  refusal,
}: {
  start: EditorStart;
  /** Back to the library, with the id of the workout last saved here (to pick it), else null. */
  onBack: (saved: string | null) => void;
  /** Ride the stored workout (`ride_load` by its id, through the app-scope load as the library's Ride this). */
  onRide: (id: string, name: string) => void;
  /** A ride load is in flight (this window's or the core's): Ride this waits. */
  loading: { any: boolean; workoutId: string | null };
  /** The last refused load, shown here when it was for this workout. */
  refusal: { workoutId: string | null; error: ApiError } | null;
}) {
  const [opened] = useState<EditorState>(() =>
    load(
      {
        id: start.id ?? "draft",
        name: start.name,
        ftp: start.ftp,
        nodes: start.nodes,
        vars: start.vars,
      },
      start.dsl,
    ),
  );
  const [s, setS] = useState<EditorState>(opened);
  const [name, setName] = useState(start.name);
  const [stored, setStored] = useState<Stored>({
    id: start.id,
    name: start.name,
    saved: opened.saved,
  });
  const [compiled, setCompiled] = useState<CompiledView | null>(start.compiled);
  // The core's value of each variable, with the saved tree it was compiled from: shown only for that tree, so while a
  // compile is pending or refused the rows show none ("$rest = …"), never a stale value (DESIGN §5.7).
  const [valsFor, setValsFor] = useState<{
    saved: Saved | null;
    vals: Values;
  }>(() => ({
    saved: start.compiled ? opened.saved : null,
    vals: values(start.compiled?.vars),
  }));
  // The variable whose form is open (ADR-0008 §2.12).
  const [openVar, setOpenVar] = useState<string | null>(null);
  // A command that failed: the compile of the saved tree, the last parse, the last save. Each clears on its own next
  // success.
  const [compileFailure, setCompileFailure] = useState<ApiError | null>(null);
  const [parseFailure, setParseFailure] = useState<ApiError | null>(null);
  const [saveFailure, setSaveFailure] = useState<ApiError | null>(null);
  const [saving, setSaving] = useState(false);
  const [ask, setAsk] = useState<Ask | null>(null);
  const failure = saveFailure ?? parseFailure ?? compileFailure;
  const root = useRef<HTMLDivElement>(null);
  // Outline edits (#653): why the last one was refused; the row to focus once one is committed; whether one is being
  // checked by the core (another waits for it: a second click is dropped); fresh ids for the nodes they add.
  const [outlineRefusal, setOutlineRefusal] = useState<{
    why: string;
    /** Where it is said: under the toolbar, or under the form's Apply (beside the edit that was refused). */
    at: At;
  } | null>(null);
  // What the last committed outline edit says (an unbind), where it is said; cleared by the next edit or selection.
  const [outlineDone, setOutlineDone] = useState<{
    what: string;
    at: At;
  } | null>(null);
  // Set by a toolbar action or an undo/redo from the outline: once the state has changed, focus goes to the selected
  // row, or (nothing selected, e.g. the only node deleted) to the toolbar's first enabled button, Add step, so focus is
  // never dropped to the page and Cmd/Ctrl+Z still reaches the editor.
  const refocus = useRef(false);
  useEffect(() => {
    if (!refocus.current) return;
    refocus.current = false;
    const el = root.current;
    (
      el?.querySelector<HTMLElement>(
        '#editor-outline [aria-selected="true"]',
      ) ??
      el?.querySelector<HTMLElement>("[role=toolbar] button:not(:disabled)")
    )?.focus();
  }, [s]);
  const checking = useRef(false);
  const nextId = useRef(0);
  const fresh = () => `outline-${++nextId.current}`;
  const latest = useRef(s);
  useEffect(() => {
    latest.current = s;
  });

  // The summary and the profile follow the saved tree: each change is compiled by the core; an answer for a tree that
  // is no longer saved is dropped. A copy's first tree is the library's, already compiled; a new workout's is not.
  const saved = s.saved;
  const meta = s.workout;
  const vals = valsFor.saved === saved ? valsFor.vals : NO_VALUES;
  const compiledFor = useRef<Saved | null>(start.compiled ? saved : null);
  useEffect(() => {
    if (compiledFor.current === saved) return;
    let current = true;
    void api(
      commands.compileWorkout({
        ...meta,
        nodes: [...saved.nodes],
        vars: [...saved.vars],
      }),
    ).then((r) => {
      if (!current) return;
      compiledFor.current = saved;
      if (r.status === "ok") {
        setCompiled(r.data);
        setValsFor({ saved, vals: values(r.data.vars) });
        setCompileFailure(null);
      } else {
        setValsFor({ saved, vals: NO_VALUES });
        setCompileFailure(r.error);
      }
    });
    return () => {
      current = false;
    };
  }, [saved, meta]);

  const edit = (text: string, at: number) => {
    setS((st) => typed(st, text, at));
    void api(commands.parseDsl(text, s.workout.ftp)).then((r) => {
      if (r.status === "ok") {
        setParseFailure(null);
        setS((st) => parsed(st, text, r.data));
      } else setParseFailure(r.error);
    });
  };

  // Why the outline cannot be edited now: an edit commits a tree with its canonical text, which would drop a draft the
  // rider typed and the core has not read, or one it refused.
  const outlineBlocked = s.lock
    ? "Accept or reject the suggestion to edit the outline."
    : s.problem
      ? "Fix the text to edit the outline."
      : s.draft !== s.saved.text
        ? "The outline waits until the text is read."
        : null;
  /**
   * Commit an outline edit (DESIGN §5.7): the core prints the tree (`print_dsl`) and reads that text back
   * (`parse_dsl`); a text it refuses is a tree the text could not hold (a 0 s step, a negative target), so the edit is
   * refused with the core's message and nothing changes. Otherwise the tree the core read back is committed with that
   * text as one undo step (so tree and text cannot drift), its edited node selected (by path: the parse gives fresh
   * ids) and, for a toolbar action, focused. An edit checked while the workout or the text changed (the rider typed)
   * is refused, so no typed key is lost.
   */
  const outlineEdit = async (
    { nodes, vars: newVars, select: to, done }: OutlineChange,
    at: At,
  ) => {
    if (checking.current || outlineBlocked) return;
    const refuse = (why: string) => {
      setOutlineDone(null);
      setOutlineRefusal({ why, at });
    };
    checking.current = true;
    const base = latest.current.saved;
    try {
      const printed = await api(
        commands.printDsl([...(newVars ?? base.vars)], nodes),
      );
      if (printed.status !== "ok") return refuse(printed.error.message);
      const back = await api(commands.parseDsl(printed.data, s.workout.ftp));
      if (back.status !== "ok") return refuse(back.error.message);
      if (back.data.outcome === "invalid")
        return refuse(back.data.problem.message);
      if (latest.current.saved !== base)
        return refuse("The workout changed while this edit was checked.");
      if (latest.current.draft !== base.text)
        return refuse("The text was edited while this edit was checked.");
      const { nodes: read, vars = [] } = back.data;
      const path = to === null ? null : pathOf(nodes, to);
      const pick = path === null ? null : (nodeAt(read, path)?.id ?? null);
      setOutlineRefusal(null);
      setOutlineDone(done ? { what: done, at } : null);
      // A toolbar action moves focus to the edited row; the form keeps it, as it edits in place. The flag is set only
      // with the commit itself, so a state that did not change never leaves it set for a later keystroke.
      setS((st) => {
        if (st.saved !== base || st.draft !== base.text) return st;
        if (at === "toolbar") refocus.current = true;
        return applied(st, read, printed.data, pick, vars);
      });
    } finally {
      checking.current = false;
    }
  };

  /**
   * Edit a variable (ADR-0008 §2.12): the core prints the workout, the declaration's line is written with the new
   * expression, and the core reads that text back. Read, it is committed as one undo step and every use follows; not
   * read (a slip such as "90 %", or a type change that breaks a use), it is refused in the form with the core's message
   * and nothing changes: the text and the outline stay as they were (DESIGN §5.7). Refused as an outline edit is when
   * the workout or the text changed meanwhile.
   */
  const editVar = async (index: number, name: string, expr: string) => {
    if (checking.current || outlineBlocked) return;
    const refuse = (why: string) => {
      setOutlineDone(null);
      setOutlineRefusal({ why, at: "var" });
    };
    if (expr.trim() === "") return refuse("Value: enter a value");
    checking.current = true;
    const base = latest.current.saved;
    try {
      const printed = await api(
        commands.printDsl([...base.vars], [...base.nodes]),
      );
      if (printed.status !== "ok") return refuse(printed.error.message);
      const text = withDeclaration(printed.data, index, name, expr.trim());
      const back = await api(commands.parseDsl(text, s.workout.ftp));
      if (back.status !== "ok") return refuse(back.error.message);
      if (back.data.outcome === "invalid")
        return refuse(back.data.problem.message);
      if (latest.current.saved !== base)
        return refuse("The workout changed while this edit was checked.");
      if (latest.current.draft !== base.text)
        return refuse("The text was edited while this edit was checked.");
      const read = back.data;
      setOutlineRefusal(null);
      setOutlineDone(null);
      setS((st) =>
        st.saved !== base || st.draft !== base.text
          ? st
          : rewritten(st, text, read),
      );
    } finally {
      checking.current = false;
    }
  };
  /** Inline a variable (ADR-0008 §2.12): the core replaces each use, then the result commits as an outline edit. */
  const inlineVar = async (name: string) => {
    if (checking.current || outlineBlocked) return;
    const base = latest.current.saved;
    const r = await api(
      commands.inlineVar([...base.vars], [...base.nodes], name, s.workout.ftp),
    );
    if (r.status !== "ok")
      return setOutlineRefusal({ why: r.error.message, at: "var" });
    if (latest.current.saved !== base)
      return setOutlineRefusal({
        why: "The workout changed while this edit was checked.",
        at: "var",
      });
    await outlineEdit(
      { nodes: r.data.nodes, vars: r.data.vars, select: s.selection },
      "var",
    );
  };
  /** Delete a variable: refused with its uses while anything uses it (ADR-0008 §2.12), else an outline edit. */
  const deleteVar = (name: string) => {
    const used = deleteRefusal(saved, name);
    if (used) {
      setOutlineDone(null);
      return setOutlineRefusal({ why: used, at: "var" });
    }
    void outlineEdit(
      {
        nodes: [...saved.nodes],
        vars: saved.vars.filter((d) => d.name !== name),
        select: s.selection,
      },
      "var",
    );
  };

  // Unsaved: the name, the tree or a text typed past it differs from the library's version (undoing back to it is
  // clean again). A copy or a new workout not yet saved is not "unsaved" until it is changed: leaving it drops nothing
  // the rider made.
  const dirty =
    name.trim() !== stored.name ||
    s.saved !== stored.saved ||
    s.draft !== s.saved.text;
  const error = compiled?.issues.find((i) => i.severity === "error") ?? null;
  // Why Save cannot store this now; the core refuses the same (library.rs `Library::save`), the page says so first.
  // A text typed past the saved tree is not stored until the core has parsed it: Save waits, so it never stores the
  // tree from before the last keystrokes.
  const unsaveable = s.problem
    ? "Fix the text to save the workout."
    : parseFailure
      ? "The text could not be read, so the workout cannot be saved."
      : s.draft !== s.saved.text
        ? "Reading the text…"
        : name.trim() === ""
          ? "Give the workout a name to save it."
          : compileFailure
            ? "A workout that does not compile cannot be saved."
            : error
              ? `Can’t save until the error is fixed: ${error.message}`
              : null;
  const canSave =
    unsaveable === null && !saving && (stored.id === null || dirty);

  /** Store what is open, as an update of the stored workout or as a new one; the stored id, or null if refused. */
  const save = async (asNew: boolean): Promise<string | null> => {
    const tree = s.saved;
    const trimmed = name.trim();
    setSaving(true);
    const r = await api(
      commands.workoutSave(asNew ? null : stored.id, {
        name: trimmed,
        ftp: s.workout.ftp,
        nodes: [...tree.nodes],
        vars: [...tree.vars],
      }),
    );
    setSaving(false);
    if (r.status !== "ok") {
      setSaveFailure(r.error);
      return null;
    }
    setSaveFailure(null);
    setName(trimmed);
    setStored({ id: r.data, name: trimmed, saved: tree });
    return r.data;
  };

  // Leaving through the rail asks as Back to library does (router.ts `setLeaveGuard`); without unsaved changes it
  // closes the editor and goes.
  const leaveWith = useCallback(
    (then?: () => void) => {
      if (dirty) setAsk({ why: "leave", then });
      else {
        onBack(stored.id);
        then?.();
      }
    },
    [dirty, onBack, stored.id],
  );
  useEffect(
    () =>
      setLeaveGuard((go) => {
        leaveWith(go);
        return true;
      }),
    [leaveWith],
  );
  // Closing the window (its close button, or Cmd+Q, which asks each window to close) asks the same while there are
  // unsaved changes; without any, nothing listens and the window closes as always.
  useEffect(() => {
    if (!dirty) return;
    let remove: (() => void) | null = null;
    let gone = false;
    void windowClose
      .listen((e) => {
        e.preventDefault();
        setAsk({ why: "leave", then: () => void windowClose.destroy() });
      })
      .then((r) => {
        if (gone) r();
        else remove = r;
      });
    return () => {
      gone = true;
      remove?.();
    };
  }, [dirty]);

  const rideThis = () => {
    if (stored.id === null) return;
    if (dirty) setAsk({ why: "ride" });
    else onRide(stored.id, stored.name);
  };
  /** The dialog's answers: Save then go on, Discard and go on with the library's version, Cancel. */
  const answer = async (choice: "save" | "discard") => {
    const q = ask;
    if (!q) return;
    const id = choice === "save" ? await save(false) : stored.id;
    if (choice === "save" && id === null) return setAsk(null);
    setAsk(null);
    if (q.why === "ride") {
      if (id !== null)
        onRide(id, choice === "save" ? name.trim() : stored.name);
    } else {
      onBack(id);
      q.then?.();
    }
  };

  // Cmd/Ctrl+Z and Shift+Cmd/Ctrl+Z, only while focus is inside the editor (DESIGN §5.9): the text's own undo would
  // reach the text view alone, so the editor takes the keys and undoes in all three.
  useEffect(() => {
    const el = root.current;
    if (!el) return;
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.key.toLowerCase() !== "z")
        return;
      // A key that belongs to an IME or dead-key composition is the input method's (ADR-0011 §2.2): an undo then
      // would change the text under the composition.
      if (e.isComposing) return;
      e.preventDefault();
      // From the outline (a row or the toolbar) focus follows the restored selection, only when there was a step to
      // undo or redo (nothing to undo, or the lock, changes nothing and must not move focus later).
      const fromOutline =
        (e.target as Element).closest("#editor-outline, [role=toolbar]") !==
        null;
      setS((st) => {
        const next = e.shiftKey ? redo(st) : undo(st);
        if (next !== st && fromOutline) refocus.current = true;
        return next;
      });
    };
    el.addEventListener("keydown", onKey);
    return () => el.removeEventListener("keydown", onKey);
  }, []);

  const marked = subtree(saved.nodes, s.selection);
  const picked =
    s.selection === null
      ? null
      : (flatten(saved.nodes).find((r) => r.node.id === s.selection)?.node ??
        null);
  const at = s.problem
    ? problemLine(s.draft, s.problem.offset, s.problem.length)
    : null;
  const busy = loading.workoutId !== null && loading.workoutId === stored.id;
  const shown = name.trim() === "" ? "Untitled workout" : name;
  return (
    <div ref={root} className="page workouts editor">
      <div className="editor-head">
        <div className="editor-title">
          <h1>{shown}</h1>
          <span className="workouts-chip">
            {stored.id === null
              ? "Not saved"
              : dirty
                ? "Unsaved changes"
                : "Saved"}
          </span>
        </div>
        <div className="editor-actions">
          <button
            type="button"
            disabled={!canUndo(s)}
            onClick={() => setS(undo)}
          >
            <Undo2 {...icon} />
            Undo
          </button>
          <button
            type="button"
            disabled={!canRedo(s)}
            onClick={() => setS(redo)}
          >
            <Redo2 {...icon} />
            Redo
          </button>
          <button type="button" onClick={() => leaveWith()}>
            <ArrowLeft {...icon} />
            Back to library
          </button>
        </div>
      </div>
      <div className="editor-store">
        <label className="editor-name">
          <span>Name</span>
          <input
            type="text"
            value={name}
            maxLength={120}
            spellCheck={false}
            aria-invalid={name.trim() === "" || undefined}
            onChange={(e) => setName(e.target.value)}
          />
        </label>
        <div className="editor-actions">
          <button
            type="button"
            className="primary"
            disabled={!canSave}
            aria-busy={saving || undefined}
            aria-describedby={unsaveable ? "editor-unsaveable" : undefined}
            onClick={() => void save(false)}
          >
            <Save {...icon} />
            {saving ? "Saving…" : "Save"}
          </button>
          {stored.id !== null && (
            <button
              type="button"
              disabled={unsaveable !== null || saving}
              onClick={() => void save(true)}
            >
              <CopyPlus {...icon} />
              Save as new
            </button>
          )}
          <button
            type="button"
            disabled={stored.id === null || loading.any}
            aria-busy={busy || undefined}
            aria-describedby={
              stored.id === null ? "editor-unridden" : undefined
            }
            onClick={rideThis}
          >
            <Play {...icon} />
            {busy ? "Loading ride…" : "Ride this"}
          </button>
        </div>
        {unsaveable && (
          <p id="editor-unsaveable" className="workouts-blocked">
            {unsaveable}
          </p>
        )}
        {stored.id === null && (
          <p id="editor-unridden" className="workouts-blocked">
            Save the workout to ride it.
          </p>
        )}
      </div>
      {refusal && refusal.workoutId === stored.id && (
        <ErrorLine error={refusal.error} doing="load" />
      )}
      {failure && <ErrorLine error={failure} doing="save" />}
      <div className="editor-profile">
        {compiled && (
          <Profile
            blocks={compiled.blocks}
            totalS={compiled.totalS}
            marked={marked}
          />
        )}
      </div>
      <div className="editor-panes">
        <section className="editor-pane" aria-labelledby="editor-outline-h">
          <h2 id="editor-outline-h">Outline</h2>
          <OutlineToolbar
            actions={outlineActions(saved.nodes, s.selection)}
            blocked={outlineBlocked}
            controls={saved.nodes.length > 0 ? "editor-outline" : undefined}
            onRun={(change) => void outlineEdit(change(fresh), "toolbar")}
          />
          <div aria-live="polite">
            {outlineRefusal?.at === "toolbar" && (
              <Refused why={outlineRefusal.why} />
            )}
          </div>
          {saved.vars.length > 0 && (
            <Variables
              vars={saved.vars}
              vals={vals}
              open={openVar}
              onOpen={(name) => {
                setOutlineRefusal(null);
                setOutlineDone(null);
                setOpenVar(name);
              }}
            >
              {saved.vars.map(
                (d, i) =>
                  d.name === openVar && (
                    <VarForm
                      key={`${d.name}:${vals.get(d.name)?.expr ?? ""}`}
                      decl={d}
                      view={vals.get(d.name) ?? null}
                      blocked={outlineBlocked}
                      onApply={(expr) => void editVar(i, d.name, expr)}
                      onInline={() => void inlineVar(d.name)}
                      onDelete={() => deleteVar(d.name)}
                      refusal={
                        outlineRefusal?.at === "var" ? (
                          <Refused why={outlineRefusal.why} />
                        ) : null
                      }
                    />
                  ),
              )}
            </Variables>
          )}
          {saved.nodes.length === 0 ? (
            <p className="workouts-hint">
              No steps yet: add one, or write one in Text.
            </p>
          ) : (
            <Outline
              nodes={saved.nodes}
              selection={s.selection}
              vals={vals}
              onSelect={(id) => {
                setOutlineRefusal(null);
                setOutlineDone(null);
                setS((st) => select(st, id));
              }}
            />
          )}
          {picked && (
            <BlockForm
              // By path, not id: a commit gives every node a fresh id, and the form keeps focus across it.
              key={pathOf(saved.nodes, picked.id)?.join(".")}
              node={picked}
              version={saved}
              vals={vals}
              blocked={outlineBlocked}
              onApply={(next) => {
                const gone = unbound(picked, next);
                void outlineEdit(
                  {
                    nodes: withNode(saved.nodes, next),
                    select: next.id,
                    done:
                      gone.length > 0
                        ? `This ${picked.type === "repeat" ? "repeat" : "step"} no longer uses ${gone.map((n) => `$${n}`).join(" and ")}.`
                        : undefined,
                  },
                  "form",
                );
              }}
              onRefuse={(why) => setOutlineRefusal({ why, at: "form" })}
              refusal={
                outlineRefusal?.at === "form" ? (
                  <Refused why={outlineRefusal.why} />
                ) : outlineDone?.at === "form" ? (
                  <Done what={outlineDone.what} />
                ) : null
              }
            />
          )}
        </section>
        <section
          className="editor-pane editor-text"
          aria-labelledby="editor-text-h"
        >
          <h2 id="editor-text-h">Text</h2>
          <TextView
            draft={s.draft}
            locked={s.lock !== null}
            attributes={{
              id: "editor-dsl",
              "aria-labelledby": "editor-text-h",
              ...(s.problem
                ? {
                    "aria-invalid": "true",
                    "aria-describedby": "editor-problem",
                  }
                : {}),
            }}
            onEdit={(text) => edit(text, typingClock.now())}
            onUndo={() => setS(undo)}
            onRedo={() => setS(redo)}
          />
          {s.problem && at && (
            <p
              id="editor-problem"
              className="editor-problem"
              data-state="error"
            >
              <span data-state-label>⚠</span> {s.problem.message} (line{" "}
              {at.line}, column {at.column}). The saved workout is unchanged.{" "}
              <code className="editor-problem-line">
                {at.before}
                {at.span && <mark>{at.span}</mark>}
                {at.after}
              </code>
            </p>
          )}
        </section>
        <section className="editor-pane" aria-labelledby="editor-summary-h">
          <h2 id="editor-summary-h">Summary</h2>
          {compiled ? (
            <Summary compiled={compiled} />
          ) : (
            <p className="workouts-hint">Compiling…</p>
          )}
        </section>
      </div>
      {ask && (
        <Dialog
          title={
            ask.why === "ride"
              ? `Save changes to ${shown} before riding?`
              : `Save changes to ${shown}?`
          }
          answers={[
            {
              label: "Save",
              kind: "primary",
              disabled: unsaveable !== null || saving,
              reason: unsaveable ?? undefined,
              onClick: () => void answer("save"),
            },
            // Ride this asks only once there is a saved version (it is disabled before), which Discard rides.
            { label: "Discard", onClick: () => void answer("discard") },
            { label: "Cancel", onClick: () => setAsk(null) },
          ]}
          focus={["Save", "Cancel"]}
          onCancel={() => setAsk(null)}
        >
          <p>
            {ask.why === "ride"
              ? "Ride this rides the saved workout. Discard rides it as last saved and drops your changes."
              : stored.id === null
                ? "This workout has not been saved. Discard drops it."
                : "Discard drops your changes since the last save."}
          </p>
        </Dialog>
      )}
    </div>
  );
}
