// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  onTestFinished,
  test,
  vi,
} from "vitest";
import { App, type ViewRegistry } from "./App";
import { navigate } from "./router";
import { installDevices } from "./views/devicesBackend";
import { install as installToday } from "./views/todayBackend";
import { markSeen, seenBuild } from "./build";
import { installUi } from "./stream/uiBackend";
import {
  FAST_FORWARD_MS,
  HANDOFF_MS,
  MOTION_MS,
  STATUS_AFTER_MS,
} from "./shell/StartScreen";
import { reloadTheme } from "./theme";

/** The shell's stylesheet: vitest loads no CSS, so a test that needs the cascade adds it. */
const shellCss = readFileSync(`${import.meta.dirname}/shell.css`, "utf8");

type Listener = () => void;
/** A controllable matchMedia: dark/reduced are mutable, change listeners fire on `setDark`. */
function stubMedia(opts: { dark: boolean; reduced?: boolean }) {
  const listeners = new Set<Listener>();
  const state = { dark: opts.dark, reduced: opts.reduced ?? false };
  vi.stubGlobal("matchMedia", (q: string) => ({
    get matches() {
      return q.includes("prefers-color-scheme: dark")
        ? state.dark
        : q.includes("prefers-reduced-motion")
          ? state.reduced
          : false;
    },
    media: q,
    addEventListener: (_: string, l: Listener) => listeners.add(l),
    removeEventListener: (_: string, l: Listener) => listeners.delete(l),
  }));
  return {
    setDark(v: boolean) {
      state.dark = v;
      act(() => listeners.forEach((l) => l()));
    },
  };
}

const theme = () => document.documentElement.dataset.theme;
/** The build string every test's desktop answers; `beforeEach` records its spin-up as played (a later launch). */
const BUILD = "0.2.0-rc.1 · 7516045";
let build = BUILD;
const readBuild = () => Promise.resolve(build);
/**
 * The shell is ready when the start screen's hand-off has focused the destination. `findByRole("main")` alone
 * resolves at the DOM commit, before React's passive effects have run: the destination's route subscription
 * (`useSyncExternalStore`) and the hand-off focus. A test acting at that point races both (#274).
 */
const ready = async () => {
  const main = await screen.findByRole("main");
  await waitFor(() => expect(document.activeElement).toBe(main));
  return main;
};

beforeEach(() => {
  localStorage.clear();
  build = BUILD;
  markSeen(BUILD);
  reloadTheme();
  navigate("today");
  stubMedia({ dark: true });
  // Today is the hand-off's destination and reads the core: the rides, and the devices on the window's snapshot
  // channel, which every place has.
  installUi();
  installToday({
    others: (
      window as unknown as {
        __TAURI_INTERNALS__: {
          invoke: (cmd: string, args?: unknown) => Promise<unknown>;
        };
      }
    ).__TAURI_INTERNALS__.invoke,
  });
});
afterEach(() => {
  clearMocks();
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("rail", () => {
  test("is visible on places and hidden under ride and onboarding", async () => {
    render(<App readBuild={readBuild} />);
    await ready();
    expect(screen.getByRole("navigation", { name: "Places" })).toBeTruthy();
    for (const label of ["Today", "Workouts", "History", "Settings"])
      expect(
        screen.getByRole("button", { name: new RegExp(label) }),
      ).toBeTruthy();
    expect(
      screen
        .getByRole("button", { name: /Today/ })
        .getAttribute("aria-current"),
    ).toBe("page");

    for (const view of ["ride", "onboarding"] as const) {
      act(() => navigate(view));
      expect(screen.queryByRole("navigation", { name: "Places" })).toBeNull();
    }
    // History is a real view now: it asks the core for the ride list.
    mockIPC((cmd) => (cmd === "rides_list" ? [] : undefined));
    act(() => navigate("history"));
    expect(screen.getByRole("navigation", { name: "Places" })).toBeTruthy();
    clearMocks();
  });

  test("Today is the real view: today's ride, the devices, the last 7 days and the last ride", async () => {
    render(<App readBuild={readBuild} />);
    await ready();
    expect(
      screen.getByRole("heading", { level: 1, name: "Today" }),
    ).toBeTruthy();
    for (const name of ["Today’s ride", "Devices", "Last 7 days", "Last ride"])
      expect(screen.getByRole("region", { name })).toBeTruthy();
    expect(await screen.findByText("Sweet spot 3x12")).toBeTruthy();
  });

  test("Devices is reachable under Settings", async () => {
    installDevices();
    const user = userEvent.setup();
    render(<App readBuild={readBuild} />);
    await ready();
    await user.click(screen.getByRole("button", { name: /Settings/ }));
    await user.click(screen.getByRole("button", { name: "Devices" }));
    expect(screen.getByRole("heading", { name: "Devices" })).toBeTruthy();
    // Only the real view has these: a bare heading must not pass.
    expect(screen.getByRole("heading", { name: "Paired" })).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Scan" })).toBeTruthy();
  });
});

describe("theme", () => {
  test("auto follows prefers-color-scheme live; a manual choice overrides and persists", async () => {
    const media = stubMedia({ dark: false });
    const user = userEvent.setup();
    render(<App readBuild={readBuild} />);
    await ready();
    expect(theme()).toBe("light");
    media.setDark(true);
    expect(theme()).toBe("dark");

    await user.click(screen.getByRole("button", { name: /Settings/ }));
    await user.click(screen.getByRole("radio", { name: "Light" }));
    expect(theme()).toBe("light");
    media.setDark(true);
    expect(theme()).toBe("light"); // the OS no longer matters
    expect(
      JSON.parse(localStorage.getItem("crank.theme.v1") ?? "null"),
    ).toEqual({ v: 1, pref: "light" });
  });

  test.each([
    "{",
    '"dark"',
    '{"v":2,"pref":"dark"}',
    '{"v":1,"pref":"neon"}',
    "null",
  ])(
    "an invalid saved value (%s) falls back to auto and says so",
    async (raw) => {
      localStorage.setItem("crank.theme.v1", raw);
      reloadTheme();
      render(<App readBuild={readBuild} />);
      await ready();
      act(() => navigate("settings", "appearance"));
      expect(theme()).toBe("dark"); // system is dark; not a crash
      expect(screen.getByRole("status").textContent).toMatch(/invalid/);
      expect(
        (screen.getByRole("radio", { name: /Auto/ }) as HTMLInputElement)
          .checked,
      ).toBe(true);
    },
  );

  test("a saved choice is applied on launch", async () => {
    localStorage.setItem(
      "crank.theme.v1",
      JSON.stringify({ v: 1, pref: "light" }),
    );
    reloadTheme();
    render(<App readBuild={readBuild} />);
    expect(theme()).toBe("light");
  });
});

describe("error boundary", () => {
  test("catches a thrown view, shows role=alert, Back to Today returns", async () => {
    const err = vi.spyOn(console, "error").mockImplementation(() => {});
    const views: ViewRegistry = {
      today: () => <h1>Today view</h1>,
      workouts: () => {
        throw new Error("boom");
      },
      history: () => null,
      settings: () => null,
      ride: () => null,
      onboarding: () => null,
      resume: () => null,
    };
    const user = userEvent.setup();
    render(<App readBuild={readBuild} views={views} />);
    await ready();
    await user.click(screen.getByRole("button", { name: /Workouts/ }));
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toMatch(/boom/);
    await user.click(screen.getByRole("button", { name: "Back to Today" }));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("heading", { name: "Today view" })).toBeTruthy();
    err.mockRestore();
  });
});

describe("keys dialog", () => {
  test("? opens it, Tab is trapped, Escape closes it and is consumed, focus returns", async () => {
    const user = userEvent.setup();
    const behind = vi.fn();
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && behind();
    document.addEventListener("keydown", onKey);
    onTestFinished(() => document.removeEventListener("keydown", onKey));
    render(<App readBuild={readBuild} />);
    await ready();
    const today = screen.getByRole("button", { name: /Today/ });
    today.focus();

    await user.keyboard("?");
    const dialog = screen.getByRole("dialog", { name: "Keyboard" });
    const close = screen.getByRole("button", { name: "Close" });
    expect(document.activeElement).toBe(close);
    await user.tab();
    expect(dialog.contains(document.activeElement)).toBe(true);
    await user.tab({ shift: true });
    expect(dialog.contains(document.activeElement)).toBe(true);

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(behind).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(today);
  });

  test("? typed into a field does not open it", async () => {
    render(<App readBuild={readBuild} />);
    await ready();
    const field = document.body.appendChild(document.createElement("input"));
    field.focus();
    fireEvent.keyDown(field, { key: "?" });
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("start screen hand-off", () => {
  test("the destination is focused at once, the screen is inert, then removed after the fade", async () => {
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    const main = screen.getByRole("main");
    expect(document.activeElement).toBe(main);
    const start = screen.getByLabelText("crank is starting");
    expect(start.hasAttribute("inert")).toBe(true);
    await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS - 1));
    expect(screen.queryByLabelText("crank is starting")).not.toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(screen.queryByLabelText("crank is starting")).toBeNull();
  });

  test("prefers-reduced-motion removes it at once", async () => {
    stubMedia({ dark: true, reduced: true });
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByLabelText("crank is starting")).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("main"));
  });

  test("a slow boot shows the status line at 1.2 s, a fast one never does; ready lands within the budget", async () => {
    vi.useFakeTimers();
    let resolve!: () => void;
    const slow = () => new Promise<void>((r) => (resolve = r));
    render(<App readBuild={readBuild} waitForCore={slow} />);
    await act(() => vi.advanceTimersByTimeAsync(STATUS_AFTER_MS - 1));
    expect(screen.queryByRole("status")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(screen.getByRole("status").textContent).toMatch(/Starting crank/);
    await act(async () => resolve());
    expect(document.activeElement).toBe(screen.getByRole("main"));
    expect(screen.queryByRole("status")).toBeNull();
  });

  test("a failed boot shows role=alert with Try again, which starts a fresh attempt", async () => {
    let calls = 0;
    const wait = () =>
      ++calls === 1
        ? Promise.reject(new Error("its saved state could not be opened"))
        : Promise.resolve();
    const user = userEvent.setup();
    render(<App readBuild={readBuild} waitForCore={wait} />);
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(
      /can’t start.*saved state could not be opened/,
    );
    expect(screen.queryByRole("main")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.getByRole("main")).toBeTruthy());
    expect(calls).toBe(2);
  });
});

describe("once-per-version spin-up (#552)", () => {
  const starting = () => screen.queryByLabelText("crank is starting");
  /** The motion's painted t (StartScreen's `data-t`). */
  const paintedT = () =>
    Number(
      starting()?.querySelector<HTMLElement>(".start-wordmark")?.dataset.t,
    );
  /** One animation frame on the fake clock. */
  const FRAME = 16;

  test("the first launch of a build holds the hand-off until the motion ends, then records the build", async () => {
    localStorage.clear();
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    // The core is ready at once, but nothing is handed off yet.
    expect(screen.queryByRole("main")).toBeNull();
    expect(starting()?.hasAttribute("inert")).toBe(false);
    await act(() => vi.advanceTimersByTimeAsync(MOTION_MS - FRAME));
    expect(screen.queryByRole("main")).toBeNull();
    expect(paintedT()).toBeLessThan(MOTION_MS);
    expect(seenBuild()).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(2 * FRAME));
    expect(paintedT()).toBe(MOTION_MS);
    expect(document.activeElement).toBe(screen.getByRole("main"));
    expect(starting()?.hasAttribute("inert")).toBe(true);
    expect(seenBuild()).toBe(BUILD);
    await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS));
    expect(starting()).toBeNull();
  });

  test("a later launch of the same build hands off at once, the motion running on under the fade", async () => {
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(document.activeElement).toBe(screen.getByRole("main"));
    expect(starting()?.hasAttribute("inert")).toBe(true);
    const t = paintedT();
    expect(t).toBeLessThan(MOTION_MS);
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(paintedT()).toBeGreaterThan(t);
  });

  test("a version change holds again", async () => {
    build = "0.2.0-rc.2 · 89abcde";
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(MOTION_MS - FRAME));
    expect(screen.queryByRole("main")).toBeNull();
    expect(seenBuild()).toBe(BUILD);
    await act(() => vi.advanceTimersByTimeAsync(2 * FRAME));
    expect(document.activeElement).toBe(screen.getByRole("main"));
    expect(seenBuild()).toBe("0.2.0-rc.2 · 89abcde");
  });

  test("paused animation frames (a webview launched hidden) still end the hold at the motion's length", async () => {
    localStorage.clear();
    vi.useFakeTimers();
    const raf = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation(() => 0);
    try {
      render(<App readBuild={readBuild} />);
      await act(() => vi.advanceTimersByTimeAsync(MOTION_MS - 1));
      expect(screen.queryByRole("main")).toBeNull();
      expect(paintedT()).toBe(0);
      await act(() => vi.advanceTimersByTimeAsync(1));
      expect(paintedT()).toBe(MOTION_MS);
      expect(document.activeElement).toBe(screen.getByRole("main"));
      expect(seenBuild()).toBe(BUILD);
    } finally {
      raf.mockRestore();
    }
  });

  test("reduced motion is never held: the settled wordmark, removed at once, nothing recorded", async () => {
    localStorage.clear();
    stubMedia({ dark: true, reduced: true });
    vi.useFakeTimers();
    render(<App readBuild={readBuild} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(starting()).toBeNull();
    expect(document.activeElement).toBe(screen.getByRole("main"));
    await act(() => vi.advanceTimersByTimeAsync(MOTION_MS + FRAME));
    expect(seenBuild()).toBeNull();
  });

  test("a boot failure during the hold shows the alert at once; Try again does not restart the motion", async () => {
    localStorage.clear();
    vi.useFakeTimers();
    let calls = 0;
    const wait = () =>
      ++calls === 1
        ? new Promise<void>((_, reject) =>
            setTimeout(() => reject(new Error("the store is locked")), 300),
          )
        : Promise.resolve();
    render(<App readBuild={readBuild} waitForCore={wait} />);
    await act(() => vi.advanceTimersByTimeAsync(300));
    expect(screen.getByRole("alert").textContent).toMatch(
      /can’t start.*the store is locked/,
    );
    const atFailure = paintedT();
    expect(atFailure).toBeLessThan(MOTION_MS);
    await act(async () =>
      fireEvent.click(screen.getByRole("button", { name: "Try again" })),
    );
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(calls).toBe(2);
    expect(paintedT()).toBeGreaterThanOrEqual(atFailure);
    // Ready now, but still the first launch of this build: held until the one motion ends.
    expect(screen.queryByRole("main")).toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(MOTION_MS));
    expect(document.activeElement).toBe(screen.getByRole("main"));
  });

  test("the start screen shows the build's version string; a build that cannot be read is a boot failure", async () => {
    vi.useFakeTimers();
    let resolve!: () => void;
    render(
      <App
        readBuild={readBuild}
        waitForCore={() => new Promise<void>((r) => (resolve = r))}
      />,
    );
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(within(starting()!).getByText(BUILD)).toBeTruthy();
    await act(async () => resolve());
    cleanup();
    render(
      <App readBuild={() => Promise.reject("command app_build not found")} />,
    );
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.getByRole("alert").textContent).toMatch(
      /didn’t come up: command app_build not found/,
    );
  });
});

describe("skipping the spin-up (#798)", () => {
  // A gesture a test leaves open (a press never let go) ends with the window's focus, as it does in the app.
  afterEach(() => {
    window.dispatchEvent(new Event("blur"));
  });
  const starting = () => screen.queryByLabelText("crank is starting");
  const paintedT = () =>
    Number(
      starting()?.querySelector<HTMLElement>(".start-wordmark")?.dataset.t,
    );
  const FRAME = 16;
  /** Today with one button that counts its clicks: anything reaching the app underneath shows here. */
  const tapped = vi.fn();
  const views: ViewRegistry = {
    today: () => (
      <button type="button" onClick={tapped}>
        Ride this
      </button>
    ),
    workouts: () => null,
    history: () => null,
    settings: () => null,
    ride: () => null,
    onboarding: () => null,
    resume: () => null,
  };
  /** A whole mouse click or tap on `el`, as the browser sends it (a press's click counts it: `detail` 1). */
  const press = (el: Element, pointerType = "mouse") => {
    fireEvent.pointerDown(el, { pointerType });
    fireEvent.mouseDown(el);
    fireEvent.pointerUp(el, { pointerType });
    fireEvent.mouseUp(el);
    fireEvent.click(el, { detail: 1 });
  };
  /** The first launch of this build (held), with the core ready at once, `at` ms into the motion. */
  const firstLaunch = async (at: number) => {
    localStorage.clear();
    tapped.mockClear();
    vi.useFakeTimers();
    render(<App readBuild={readBuild} views={views} />);
    await act(() => vi.advanceTimersByTimeAsync(at));
    expect(screen.queryByRole("main")).toBeNull();
  };

  test("the motion is ~4 s (owner: 3–5 s) and the fade 500 ms", () => {
    expect(MOTION_MS).toBeGreaterThanOrEqual(3000);
    expect(MOTION_MS).toBeLessThanOrEqual(5000);
    expect(HANDOFF_MS).toBe(500);
    expect(FAST_FORWARD_MS).toBeGreaterThanOrEqual(250);
    expect(FAST_FORWARD_MS).toBeLessThanOrEqual(300);
  });

  const inputs: [string, () => void][] = [
    ["a click", () => press(starting()!)],
    ["a tap", () => press(starting()!, "touch")],
    [
      "a key",
      () => {
        fireEvent.keyDown(document.body, { key: "a", code: "KeyA" });
        fireEvent.keyUp(document.body, { key: "a", code: "KeyA" });
      },
    ],
    // Assistive technology activates with a click and no press before it.
    ["a bare click", () => fireEvent.click(starting()!)],
  ];
  test.each(inputs)(
    "%s fast-forwards: an eased run to rest over FAST_FORWARD_MS, then the hand-off and the fade",
    async (_, input) => {
      await firstLaunch(1000);
      const from = paintedT();
      act(input);
      // Frame by frame: from the current frame (no jump cut), always onwards, at rest only at the end of the run.
      const seen = [from];
      for (let w = FRAME; w < FAST_FORWARD_MS; w += FRAME) {
        await act(() => vi.advanceTimersByTimeAsync(FRAME));
        seen.push(paintedT());
      }
      expect(seen.every((t, i) => i === 0 || t >= seen[i - 1]!)).toBe(true);
      expect(seen[1]! - from).toBeLessThan((MOTION_MS - from) / 10);
      expect(seen.at(-1)!).toBeLessThan(MOTION_MS);
      expect(screen.queryByRole("main")).toBeNull();
      await act(() => vi.advanceTimersByTimeAsync(FRAME));
      expect(paintedT()).toBe(MOTION_MS);
      expect(document.activeElement).toBe(screen.getByRole("main"));
      expect(seenBuild()).toBe(BUILD);
      await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS - 1));
      expect(starting()).not.toBeNull();
      await act(() => vi.advanceTimersByTimeAsync(1));
      expect(starting()).toBeNull();
      expect(tapped).not.toHaveBeenCalled();
    },
  );

  test("paused animation frames still bring a fast-forward to rest on the clock", async () => {
    await firstLaunch(1000);
    const raf = vi
      .spyOn(window, "requestAnimationFrame")
      .mockImplementation(() => 0);
    try {
      act(() => press(starting()!));
      await act(() => vi.advanceTimersByTimeAsync(FAST_FORWARD_MS));
      expect(paintedT()).toBe(MOTION_MS);
      expect(document.activeElement).toBe(screen.getByRole("main"));
    } finally {
      raf.mockRestore();
    }
  });

  test("a second input during the fast-forward skips to the fade, the run going on under it", async () => {
    await firstLaunch(1000);
    act(() => press(starting()!));
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    act(() => press(starting()!));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(document.activeElement).toBe(screen.getByRole("main"));
    expect(starting()?.hasAttribute("inert")).toBe(true);
    expect(seenBuild()).toBe(BUILD);
    const t = paintedT();
    expect(t).toBeLessThan(MOTION_MS);
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(paintedT()).toBeGreaterThan(t);
    await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS - FRAME));
    expect(starting()).toBeNull();
    expect(tapped).not.toHaveBeenCalled();
  });

  test("no click-through: the rest of a skipping press, held through the fade, never reaches the app", async () => {
    await firstLaunch(1000);
    act(() => press(starting()!));
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    // The second press releases the hand-off on its way down: Today is live underneath before it is let go.
    fireEvent.pointerDown(starting()!);
    await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS));
    expect(starting()).toBeNull();
    const button = screen.getByRole("button", { name: "Ride this" });
    fireEvent.pointerUp(button);
    fireEvent.mouseUp(button);
    fireEvent.click(button, { detail: 1 });
    fireEvent.doubleClick(button, { detail: 2 });
    expect(tapped).not.toHaveBeenCalled();
    // The gesture is over: the next click is the rider's, on Today.
    await act(() => vi.advanceTimersByTimeAsync(0));
    press(button);
    expect(tapped).toHaveBeenCalledTimes(1);
  });

  test("no click-through by key: a skipping key's repeats and release never reach the app", async () => {
    await firstLaunch(1000);
    const key = { key: "?", code: "Slash", shiftKey: true };
    fireEvent.keyDown(document.body, key);
    // `?` opens the keys dialog (App.tsx): the skip took it.
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.keyDown(document.body, { ...key, repeat: true });
    expect(screen.queryByRole("dialog")).toBeNull();
    // Still held: a second key skips to the fade, and the held `?` keeps repeating over the live destination.
    fireEvent.keyDown(document.body, { key: "Enter", code: "Enter" });
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(document.activeElement).toBe(screen.getByRole("main"));
    fireEvent.keyDown(document.activeElement!, { ...key, repeat: true });
    fireEvent.keyUp(document.activeElement!, key);
    expect(screen.queryByRole("dialog")).toBeNull();
    // Released: the next `?` is the rider's.
    fireEvent.keyDown(document.activeElement!, key);
    expect(screen.getByRole("dialog")).toBeTruthy();
  });

  /** The length of the transition the stylesheet gives `el`, in ms, its custom properties resolved (jsdom leaves a
   *  `var()` unresolved in a computed value, a browser does not). */
  const transitionMs = (el: Element) => {
    const cs = getComputedStyle(el);
    const value = cs.transition.replace(
      /var\((--[\w-]+)(?:,\s*([^)]*))?\)/g,
      (_, name: string, fallback?: string) =>
        cs.getPropertyValue(name).trim() || (fallback ?? "").trim(),
    );
    const m = /(\d+(?:\.\d+)?)(ms|s)\b/.exec(value);
    return m ? Number(m[1]) * (m[2] === "s" ? 1000 : 1) : 0;
  };

  test("the fade is HANDOFF_MS: the leaving screen's CSS transition is the constant, not a copy of it", async () => {
    const sheet = document.createElement("style");
    sheet.textContent = shellCss;
    document.head.append(sheet);
    try {
      await firstLaunch(1000);
      act(() => press(starting()!));
      await act(() => vi.advanceTimersByTimeAsync(FAST_FORWARD_MS));
      const el = starting()!;
      expect(el.hasAttribute("data-leaving")).toBe(true);
      expect(getComputedStyle(el).opacity).toBe("0");
      expect(transitionMs(el)).toBe(HANDOFF_MS);
    } finally {
      sheet.remove();
    }
  });

  test("a skipping press never seen to end (let go outside the window) takes nothing from the app after it", async () => {
    await firstLaunch(1000);
    fireEvent.pointerDown(starting()!);
    fireEvent.mouseDown(starting()!);
    // At rest, then the hand-off (begun when React commits the end of the motion) and its fade.
    await act(() => vi.advanceTimersByTimeAsync(FAST_FORWARD_MS));
    await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS));
    expect(starting()).toBeNull();
    const button = screen.getByRole("button", { name: "Ride this" });
    // A click with no press (a key on the button, assistive technology) is the rider's…
    fireEvent.click(button);
    expect(tapped).toHaveBeenCalledTimes(1);
    // …and so is the next press, all of it.
    press(button);
    expect(tapped).toHaveBeenCalledTimes(2);
  });

  test.each([
    ["with ⌘ let go", true],
    ["with no release seen at all", false],
  ])(
    "a skipping key never seen to end (let go while ⌘ is down) takes nothing from the app after it: %s",
    async (_, metaUp) => {
      await firstLaunch(1000);
      const key = { key: "?", code: "Slash", shiftKey: true };
      fireEvent.keyDown(document.body, key);
      // ⌘ goes down while `?` is held: macOS WebKit sends no key-up for a key released then.
      fireEvent.keyDown(document.body, {
        key: "Meta",
        code: "MetaLeft",
        metaKey: true,
        shiftKey: true,
      });
      if (metaUp)
        fireEvent.keyUp(document.body, {
          key: "Meta",
          code: "MetaLeft",
          shiftKey: true,
        });
      await act(() => vi.advanceTimersByTimeAsync(FAST_FORWARD_MS));
      await act(() => vi.advanceTimersByTimeAsync(HANDOFF_MS));
      expect(starting()).toBeNull();
      fireEvent.keyDown(document.activeElement!, key);
      expect(screen.getByRole("dialog")).toBeTruthy();
    },
  );

  test.each([
    ["a bare ⌘", { key: "Meta", code: "MetaLeft", metaKey: true }],
    ["a bare ⇧", { key: "Shift", code: "ShiftLeft", shiftKey: true }],
    ["a bare ⌥", { key: "Alt", code: "AltLeft", altKey: true }],
    ["a bare ⌃", { key: "Control", code: "ControlLeft", ctrlKey: true }],
    ["⌘Q", { key: "q", code: "KeyQ", metaKey: true }],
    ["⌃C", { key: "c", code: "KeyC", ctrlKey: true }],
  ])(
    "%s is not a skip: it reaches the app and the platform untouched, and the motion runs on",
    async (_, init) => {
      await firstLaunch(1000);
      const heard = vi.fn();
      window.addEventListener("keydown", heard);
      try {
        const t = paintedT();
        expect(fireEvent.keyDown(document.body, init)).toBe(true); // its default is not prevented
        fireEvent.keyUp(document.body, init);
        expect(heard).toHaveBeenCalledTimes(1);
        await act(() => vi.advanceTimersByTimeAsync(FRAME));
        expect(paintedT() - t).toBeLessThanOrEqual(2 * FRAME);
        expect(screen.queryByRole("main")).toBeNull();
      } finally {
        window.removeEventListener("keydown", heard);
      }
    },
  );

  test("a screen reader hears it can skip, while it can; the hint is not drawn", async () => {
    const hint = () => {
      const id = starting()?.getAttribute("aria-describedby");
      return id ? document.getElementById(id) : null;
    };
    await firstLaunch(1000);
    expect(hint()?.textContent).toBe("Press any key or click to skip.");
    expect(hint()?.classList.contains("sr-only")).toBe(true);
    act(() => press(starting()!));
    await act(() => vi.advanceTimersByTimeAsync(FAST_FORWARD_MS));
    expect(starting()?.hasAttribute("data-leaving")).toBe(true);
    expect(hint()).toBeNull();
    cleanup();
    // At rest on a slow boot there is nothing to skip.
    localStorage.clear();
    render(
      <App readBuild={readBuild} waitForCore={() => new Promise(() => {})} />,
    );
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(hint()).not.toBeNull();
    await act(() => vi.advanceTimersByTimeAsync(MOTION_MS));
    expect(starting()).not.toBeNull();
    expect(hint()).toBeNull();
  });

  test("once the hand-off has begun the destination takes input: a later launch is not skippable", async () => {
    tapped.mockClear();
    vi.useFakeTimers();
    render(<App readBuild={readBuild} views={views} />);
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(starting()?.hasAttribute("inert")).toBe(true);
    const t = paintedT();
    press(screen.getByRole("button", { name: "Ride this" }));
    expect(tapped).toHaveBeenCalledTimes(1);
    // The motion runs on at its own pace under the fade.
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(paintedT() - t).toBeLessThanOrEqual(2 * FRAME);
  });

  test("on a failed boot input is the alert's: Try again works and nothing is skipped", async () => {
    localStorage.clear();
    vi.useFakeTimers();
    let calls = 0;
    const wait = () =>
      ++calls === 1
        ? Promise.reject(new Error("the store is locked"))
        : new Promise<void>(() => {});
    render(<App readBuild={readBuild} waitForCore={wait} />);
    await act(() => vi.advanceTimersByTimeAsync(1000));
    expect(starting()?.hasAttribute("aria-describedby")).toBe(false); // no skip hint
    const t = paintedT();
    act(() => press(screen.getByRole("button", { name: "Try again" })));
    expect(calls).toBe(2);
    await act(() => vi.advanceTimersByTimeAsync(FRAME));
    expect(paintedT() - t).toBeLessThanOrEqual(2 * FRAME);
  });

  test("reduced motion: nothing to skip, input goes to the app", async () => {
    localStorage.clear();
    tapped.mockClear();
    stubMedia({ dark: true, reduced: true });
    vi.useFakeTimers();
    render(<App readBuild={readBuild} views={views} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(starting()).toBeNull();
    press(screen.getByRole("button", { name: "Ride this" }));
    expect(tapped).toHaveBeenCalledTimes(1);
  });
});

describe("a11y", () => {
  test("Skip to main moves focus to main", async () => {
    const user = userEvent.setup();
    render(<App readBuild={readBuild} />);
    await ready();
    await user.click(screen.getByRole("link", { name: "Skip to main" }));
    expect(document.activeElement).toBe(screen.getByRole("main"));
  });
});
