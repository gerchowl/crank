// Cold-start screen and hand-off (BRAND.md §Start screen, §F · Spin-up; #88, #552, #798). Its launch motion is
// F · Spin-up: the brand spike's pure `frame(t)` (design/brand/src/spin.ts, the same code the prototype paints), driven
// per animation frame from the clock, from the first frame, whatever the boot does. It is never restarted ("Try again"
// keeps the one motion going) and runs on under the hand-off fade. The markup at rest is the settled wordmark
// (A · Slice), so under prefers-reduced-motion nothing is driven and the final frame is what shows.
//
// The rider may skip it (#798): while the motion runs and the screen is not leaving, a click, tap or key fast-forwards
// it (`fastForward`: the rest runs to rest over SPIN.ff), and a second one during that run releases the hand-off at
// once, the run going on under the fade. Neither input, nor the rest of its gesture, reaches the app (`swallow`). A
// bare modifier or a ⌘/Ctrl shortcut is not a skip: it reaches the app and the platform untouched. A screen reader
// hears that it can skip (the hint is not drawn).
//
// When the hand-off begins is the shell's (App.tsx): at once when the core is ready, except on the first launch of a
// build, which waits for the motion to end or be skipped (`onMotionEnd`). The moment it begins (`leaving`) the
// destination (rendered underneath by the shell) is focused, this screen turns inert and fades over HANDOFF_MS (the CSS
// transition reads it from `--handoff`, set here: one source), or is removed at once under reduced motion (no fade). The slow-boot status line is inserted by a timer from the boot attempt, so a
// fast boot never shows it and a screen reader never hears it. The build's version string sits at the bottom right.
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from "react";
import {
  SPIN,
  fastForward,
  frame,
  paint,
} from "../../../design/brand/src/spin.ts";
import {
  CONCEPTS,
  focusShift,
  svg,
} from "../../../design/brand/src/wordmark.ts";
import type { ThemeMode } from "../theme";

/** The boot status line appears only when a boot outlasts this (BRAND.md §Motion budget). */
export const STATUS_AFTER_MS = 1200;
/** Cross-fade to the destination (#798). */
export const HANDOFF_MS = 500;
/** F · Spin-up's length: at rest on the wordmark from here (BRAND.md §F · Spin-up, Timing). */
export const MOTION_MS = SPIN.end;
/** A skipped motion's run to rest (BRAND.md §F · Spin-up, Skip). */
export const FAST_FORWARD_MS = SPIN.ff;

export type Boot =
  | { phase: "booting"; attempt: number }
  | { phase: "ready" }
  | { phase: "failed"; detail: string };

export const reducedMotion = () =>
  typeof matchMedia === "function" &&
  matchMedia("(prefers-reduced-motion: reduce)").matches;

// The wordmark paints with the start screen's roles (theme.css `.start[data-mode]`), never hex. The SVG is the brand
// spike's generated drawing, so it is markup, not a JSX `<svg>`: a brand graphic (`data-graphic`), not an icon
// (DESIGN §18.7 rule 4); its wrapper names it. The wrapper carries the shift that centres the letters' optical centre,
// so the drawing stays inside the box that lays it out.
const COLOURS = { ink: "var(--start-ink)", accent: "var(--start-accent)" };
const WORDMARK = svg("spin", COLOURS, "start", ' data-graphic=""');
const CENTRE = {
  "--focus-shift": `${focusShift(CONCEPTS.spin.build(COLOURS, "start"))}%`,
} as CSSProperties;
/** The hand-off fade's length for shell.css (`.start[data-leaving]`): HANDOFF_MS is its only source. */
const FADE = { "--handoff": `${HANDOFF_MS}ms` } as CSSProperties;
const HINT_ID = "start-skip-hint";

export function StartScreen({
  boot,
  mode,
  build,
  leaving,
  onRetry,
  onGone,
  onMotionEnd,
}: {
  boot: Boot;
  mode: ThemeMode;
  /** This build's version string, once read. */
  build: string | null;
  /** The hand-off has begun: the destination is live underneath. */
  leaving: boolean;
  onRetry: () => void;
  onGone: () => void;
  /** F · Spin-up has reached its rest, or the rider skipped it; called once (never under reduced motion: there is
   *  no motion). */
  onMotionEnd: () => void;
}) {
  const art = useRef<HTMLDivElement>(null);
  const motionEnd = useRef(onMotionEnd);
  // Whether an input is the rider's skip: not once the hand-off has begun (the destination is live and takes it), nor
  // on a failed boot (the alert and its Try again take it).
  const skippable = useRef(false);
  useLayoutEffect(() => {
    motionEnd.current = onMotionEnd;
    skippable.current = !leaving && boot.phase !== "failed";
  });
  const [slowAttempt, setSlowAttempt] = useState(0);
  // The motion is running (so skippable): never under reduced motion, until it is at rest.
  const [moving, setMoving] = useState(() => !reducedMotion());
  const attempt = boot.phase === "booting" ? boot.attempt : 0;

  // The motion, once per mount: t follows the clock from the first frame, or after a skip the fast-forward from where
  // it was, capped at the rest. `data-t` reports the painted t (tests). Painted before the first paint, so the
  // settled wordmark never flashes first.
  useLayoutEffect(() => {
    const wrap = art.current;
    const drawing = wrap?.querySelector("svg");
    if (!wrap || !drawing || reducedMotion()) return;
    const draw = (t: number) => {
      paint(drawing, frame(t), COLOURS);
      wrap.dataset.t = String(Math.round(t));
    };
    const t0 = performance.now();
    let at = (now: number) => Math.min(now - t0, SPIN.end);
    let raf = 0;
    let ended = false;
    let released = false;
    let skips = 0;
    let bound: ReturnType<typeof setTimeout>;
    const release = () => {
      if (released) return;
      released = true;
      motionEnd.current();
    };
    const stop = () => {
      ended = true;
      cancelAnimationFrame(raf);
      clearTimeout(bound);
      for (const type of SKIP_INPUTS)
        document.removeEventListener(type, skip, true);
    };
    const end = () => {
      if (ended) return;
      stop();
      draw(SPIN.end);
      setMoving(false);
      release();
    };
    const tick = () => {
      const t = at(performance.now());
      if (t >= SPIN.end) return end();
      draw(t);
      raf = requestAnimationFrame(tick);
    };
    // A webview that launches hidden may pause animation frames (WKWebView does): the clock, not the frames, bounds
    // the motion, so it is at rest and the hand-off free at its end whether or not a frame was painted.
    bound = setTimeout(end, SPIN.end);
    // The rider's skip: the first input fast-forwards from the current t, a second one (during that run) releases the
    // hand-off at once. A click with no pointer press before it (assistive technology's activation) counts too; a
    // pointer's own click is part of its swallowed gesture and never gets here.
    const skip = (e: Event) => {
      if (!skippable.current) return;
      if (e instanceof KeyboardEvent && (e.repeat || !skipKey(e))) return;
      swallow(e);
      if (skips++) return release();
      const now = performance.now();
      const from = at(now);
      at = (x) => fastForward(from, x - now);
      clearTimeout(bound);
      bound = setTimeout(end, SPIN.ff);
    };
    // Capture on the document: before the app's own listeners (React's root, the `?` key), after `swallow`'s.
    for (const type of SKIP_INPUTS) document.addEventListener(type, skip, true);
    draw(0);
    raf = requestAnimationFrame(tick);
    return stop;
  }, []);

  useEffect(() => {
    if (!attempt) return;
    const t = setTimeout(() => setSlowAttempt(attempt), STATUS_AFTER_MS);
    return () => clearTimeout(t);
  }, [attempt]);

  useEffect(() => {
    if (!leaving) return;
    document.querySelector<HTMLElement>("[data-destination]")?.focus();
    if (reducedMotion()) return onGone();
    const t = setTimeout(onGone, HANDOFF_MS);
    return () => clearTimeout(t);
  }, [leaving, onGone]);

  const hint = moving && !leaving && boot.phase !== "failed";
  return (
    <section
      className="start"
      data-mode={mode}
      aria-label="crank is starting"
      aria-describedby={hint ? HINT_ID : undefined}
      inert={leaving}
      data-leaving={leaving ? "" : undefined}
      style={FADE}
    >
      <div
        ref={art}
        className="start-wordmark"
        role="img"
        aria-label="crank"
        style={CENTRE}
        dangerouslySetInnerHTML={{ __html: WORDMARK }}
      />
      {hint && (
        <p id={HINT_ID} className="sr-only">
          Press any key or click to skip.
        </p>
      )}
      {boot.phase === "booting" && slowAttempt === boot.attempt && (
        <p className="start-status" role="status">
          Starting crank…
        </p>
      )}
      {boot.phase === "failed" && (
        // DESIGN P6: what broke, what the app did, what to do. Replaces the status line at once.
        <div className="start-error" role="alert">
          <p>
            <b>crank can’t start.</b> The ride core didn’t come up:{" "}
            {boot.detail}.
          </p>
          <p>
            Your rides and settings were not touched, and nothing is recording.
          </p>
          <p>
            <button type="button" className="start-retry" onClick={onRetry}>
              Try again
            </button>{" "}
            <span>If it fails again, quit and reopen crank.</span>
          </p>
        </div>
      )}
      {build !== null && <p className="start-build">{build}</p>}
    </section>
  );
}

/** The rider's skip inputs: a press (mouse, touch, pen), a key, or a click with no press (assistive technology). */
const SKIP_INPUTS = ["pointerdown", "keydown", "click"] as const;
/** Pointer events that belong to a press already taken, and the keyboard events of a key already taken. */
const POINTER_REST = [
  "pointerup",
  "pointercancel",
  "mousedown",
  "mouseup",
  "click",
  "auxclick",
  "dblclick",
  "contextmenu",
];
const KEY_REST = ["keydown", "keypress", "keyup"];

/** Keys that only modify another (a bare ⌘, ⇧, ⌥, ⌃…). */
const MODIFIER_KEYS = new Set([
  "Meta",
  "Shift",
  "Alt",
  "AltGraph",
  "Control",
  "CapsLock",
  "Fn",
  "FnLock",
  "Hyper",
  "Super",
  "Symbol",
  "SymbolLock",
  "OS",
]);

/** Whether a key press is the rider's skip: not a bare modifier, nor a ⌘/Ctrl shortcut (⌘Q, ⌘W…), which go on to the
 *  app and the platform untouched. */
function skipKey(e: KeyboardEvent) {
  return !MODIFIER_KEYS.has(e.key) && !e.metaKey && !e.ctrlKey;
}

/**
 * Takes the rider's skip input away from the app (#798): the event itself, and the rest of its gesture — a press's
 * release and click (which land on the destination once the hand-off has begun underneath), a key's repeats and its
 * release — until the gesture ends. Listened for on the window in the capture phase, so the app's listeners (React's
 * root, the document's `?` key) never see them. This outlives the start screen: a press held through the fade is
 * still swallowed when it is let go.
 *
 * The end of a gesture may never be seen (macOS WebKit sends no key-up for a key released while ⌘ is down, nor a
 * pointer-up for a button let go outside the window), so it also ends at the first event that cannot belong to it,
 * which then goes on to the app: a new press, or a click with no press (assistive technology, a key on a button), for a
 * pointer; a fresh (not repeated) press of the same key, or a modifier let go, for a key; and the window losing focus.
 */
function swallow(e: Event) {
  e.preventDefault();
  e.stopImmediatePropagation();
  if (e.type === "click") return;
  const key = e instanceof KeyboardEvent ? e : null;
  const types = key ? KEY_REST : POINTER_REST;
  let done = false;
  const finish = () => {
    if (done) return;
    done = true;
    for (const type of types) removeEventListener(type, take, true);
    removeEventListener("pointerdown", finish, true);
    removeEventListener("blur", finish);
  };
  const take = (x: Event) => {
    if (key) {
      const k = x as KeyboardEvent;
      if (k.type === "keyup" && MODIFIER_KEYS.has(k.key)) return finish();
      if (k.code !== key.code) return; // another key: its own input
      if (k.type === "keydown" && !k.repeat) return finish();
    } else if (x.type === "click" && (x as MouseEvent).detail === 0) {
      return finish();
    }
    x.preventDefault();
    x.stopImmediatePropagation();
    // A release ends the gesture; its click (and a double click's) follows in the same task.
    if (x.type === "keyup") finish();
    else if (x.type === "pointerup" || x.type === "pointercancel")
      setTimeout(finish, 0);
  };
  for (const type of types) addEventListener(type, take, true);
  // Added during the skipping press's own dispatch, after the window's capture phase: only a later press gets here.
  if (!key) addEventListener("pointerdown", finish, true);
  addEventListener("blur", finish);
}
