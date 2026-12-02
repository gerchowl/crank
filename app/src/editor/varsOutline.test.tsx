// @vitest-environment jsdom
// The Variables rows of the outline and the step form's bound boxes (ADR-0008 §2.12, DESIGN §5.7, #744), in the real
// Workouts view on the workouts backend, which answers the editor's commands only with the core's own answers
// (editorFixture.ts, crates/crank-core/tests/fixtures/editor.json): a variable edit, Inline and a variable's delete
// commit through the core as one undo step; a delete of a used variable is refused with its uses; a number written
// over a bound value says the step no longer uses it; the library's block list marks a pinned end "(auto)".
import {
  cleanup,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { clearMocks } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, expect, test } from "vitest";
import { Rail } from "../shell/Rail";
import { navigate } from "../router";
import { Workouts } from "../views/Workouts";
import { DRAFTS } from "../views/editorFixture";
import { resetRideLoad } from "../views/rideLoad";
import { install } from "../views/workoutsBackend";
import type { WorkoutNode } from "../bindings";
import { GROUP_MS } from "./model";
import { BlockForm } from "./OutlineEdit";
import { textOf } from "./TextView";
import { typingClock } from "./WorkoutEditor";
import { windowClose } from "./windowClose";

afterEach(() => {
  cleanup();
  clearMocks();
});
let now = 0;
beforeEach(() => {
  resetRideLoad();
  navigate("workouts");
  now = 0;
  typingClock.now = () => (now += GROUP_MS);
  windowClose.listen = () => Promise.resolve(() => {});
  windowClose.destroy = () => Promise.resolve();
});
const text = (name: string) => DRAFTS[name]!.text;

/** Workouts with the built-in "Sweet spot 3x12" as the core's draft `draft`; its copy opened in the editor. */
async function open(draft: string) {
  const b = install({ trees: { "w-ss": draft } });
  const user = userEvent.setup();
  render(
    <>
      <Rail view="workouts" />
      <Workouts />
    </>,
  );
  await user.click(
    await screen.findByRole("option", { name: /Sweet spot 3x12/ }),
  );
  await user.click(
    await screen.findByRole("button", { name: "Duplicate & edit" }),
  );
  const box = (await screen.findByRole("textbox", {
    name: "Text",
  })) as HTMLElement;
  return { b, user, box };
}
const variables = () => screen.getByRole("listbox", { name: "Variables" });
const varRow = (name: string) =>
  within(variables()).getByRole("option", { name });
const outline = () => screen.getByRole("listbox", { name: "Outline" });
const undoButton = () => screen.getByRole("button", { name: "Undo" });

test("the Variables rows and the outline show each name with the core's value", async () => {
  await open("vars-editor");
  await waitFor(() => expect(varRow("$rest = $on / 2 · 2:00")).toBeTruthy());
  expect(
    within(variables())
      .getAllByRole("option")
      .map((b) => b.textContent),
  ).toEqual(["$thr = 95 %", "$on = 4:00", "$rest = $on / 2 · 2:00"]);
  const rows = within(outline())
    .getAllByRole("option")
    .map((o) => o.textContent?.replace("in the repeat above, ", ""));
  expect(rows).toEqual([
    "Warm-up · 8:00 · ramp 45 % → auto",
    "3 ×",
    "On · $on (4:00) · $thr (95 %)",
    "Off · $rest (2:00) · 50 %",
    "Cool-down · $on (4:00) · ramp 60–40 %",
  ]);
});

test("editing a variable changes every use as one undo step", async () => {
  const { user, box } = await open("vars-editor");
  await user.click(varRow("$thr = 95 %"));
  const form = screen.getByRole("form", { name: "Variable $thr" });
  const value = within(form).getByRole("textbox", { name: "Value" });
  expect((value as HTMLInputElement).value).toBe("95%");
  await user.clear(value);
  await user.type(value, "90%{Enter}");
  await waitFor(() => expect(textOf(box)).toBe(text("vars-thr-90")));
  await waitFor(() => expect(varRow("$thr = 90 %")).toBeTruthy());
  await user.click(undoButton());
  await waitFor(() => expect(textOf(box)).toBe(text("vars-editor")));
  expect((undoButton() as HTMLButtonElement).disabled).toBe(true);
});

test("a variable value the core does not read is refused in the form: the text and the outline stay", async () => {
  const { user, box } = await open("vars-editor");
  await user.click(varRow("$thr = 95 %"));
  const form = screen.getByRole("form", { name: "Variable $thr" });
  const value = within(form).getByRole("textbox", { name: "Value" });
  const slip = DRAFTS["vars-thr-slip"]!;
  if (!("problem" in slip)) throw new Error("the core refuses the slip");
  // A slip, "90 %" written the way the row shows it; then a type change that breaks a use.
  for (const [typed, why] of [
    ["90 %", slip.problem.message],
    [
      "4m",
      "'$thr' is a duration (4m); a power target is expected here, e.g. 95% or 250w",
    ],
  ] as const) {
    await user.clear(value);
    await user.type(value, `${typed}{Enter}`);
    await waitFor(() =>
      expect(
        within(form).getByText(`${why}. Nothing was changed.`, {
          exact: false,
        }),
      ).toBeTruthy(),
    );
    // What was typed stays in the box to correct; the text, the outline and the history are as they were.
    expect((value as HTMLInputElement).value).toBe(typed);
    expect(textOf(box)).toBe(text("vars-editor"));
    expect(screen.queryByText(/The saved workout is unchanged/)).toBeNull();
    expect(
      screen.queryByText(/The outline waits|Fix the text to edit the outline/),
    ).toBeNull();
    expect((undoButton() as HTMLButtonElement).disabled).toBe(true);
  }
});

test("while a compile is pending no value is shown, never a stale one (#787)", async () => {
  const { b, user, box } = await open("vars-editor");
  await waitFor(() => expect(varRow("$rest = $on / 2 · 2:00")).toBeTruthy());
  let release = () => {};
  b.compileGate = new Promise<void>((r) => (release = r));
  await user.click(varRow("$thr = 95 %"));
  const value = screen.getByRole("textbox", { name: "Value" });
  await user.clear(value);
  await user.type(value, "90%{Enter}");
  await waitFor(() => expect(textOf(box)).toBe(text("vars-thr-90")));
  const onRow = () =>
    within(outline())
      .getAllByRole("option")
      .map((o) => o.textContent?.replace("in the repeat above, ", ""))
      .find((t) => t?.startsWith("On"));
  expect(onRow()).toBe("On · $on · $thr");
  expect(varRow("$rest = …")).toBeTruthy();
  b.compileGate = null;
  release();
  await waitFor(() => expect(onRow()).toBe("On · $on (4:00) · $thr (90 %)"));
  expect(varRow("$rest = $on / 2 · 2:00")).toBeTruthy();
});

test("only a box that can hold a variable gets the bound note: a label is words (#787)", () => {
  const props = {
    version: 0,
    vals: new Map(),
    blocked: null,
    onApply: () => {},
    onRefuse: () => {},
    refusal: null,
  };
  const step: WorkoutNode = {
    type: "step",
    id: "s",
    label: "$5 coffee stop",
    end: { kind: "time", s: 60 },
    target: { kind: "pct_ftp", value: 50 },
    cadence: null,
  };
  const { unmount } = render(<BlockForm node={step} {...props} />);
  expect(screen.queryByText(/a number in its place/)).toBeNull();
  unmount();
  render(
    <BlockForm
      node={{ ...step, target: { kind: "pct_ftp", value: { var: "thr" } } }}
      {...props}
    />,
  );
  expect(
    screen.getByText(
      "$thr: a number in its place changes this step only; edit $thr under Variables to change every use.",
    ),
  ).toBeTruthy();
});

test("deleting a used variable is refused with its uses; Inline replaces them as one undo step", async () => {
  const { user, box } = await open("vars-editor");
  await user.click(varRow("$on = 4:00"));
  await user.click(screen.getByRole("button", { name: "Delete $on" }));
  await waitFor(() =>
    expect(
      screen.getByText(
        /\$on is used by 2 blocks and 1 declaration \(\$rest\)\. Nothing was changed\./,
      ),
    ).toBeTruthy(),
  );
  expect(textOf(box)).toBe(text("vars-editor"));
  await user.click(screen.getByRole("button", { name: "Inline $on" }));
  await waitFor(() => expect(textOf(box)).toBe(text("vars-on-inlined")));
  expect(
    within(variables())
      .getAllByRole("option")
      .map((b) => b.textContent),
  ).toEqual(["$thr = 95 %", "$rest = 4m / 2 · 2:00"]);
  await user.click(undoButton());
  await waitFor(() => expect(textOf(box)).toBe(text("vars-editor")));
});

test("an unused variable is deleted as one undo step", async () => {
  const { user, box } = await open("with-vars");
  await user.click(varRow("$spare = 5 W"));
  await user.click(screen.getByRole("button", { name: "Delete $spare" }));
  await waitFor(() => expect(textOf(box)).toBe(text("with-vars-no-spare")));
  await user.click(undoButton());
  await waitFor(() => expect(textOf(box)).toBe(text("with-vars")));
});

test("a number written over a bound value unbinds this step only, and says so", async () => {
  const { user, box } = await open("with-vars");
  await user.click(
    within(outline()).getByRole("option", { name: /Sweet spot/ }),
  );
  const form = screen.getByRole("form", { name: "Selected step" });
  const power = within(form).getByRole("textbox", { name: "Power" });
  expect((power as HTMLInputElement).value).toBe("$sst");
  expect(
    within(form).getByText(/\$sst is 90 %: a number in its place/),
  ).toBeTruthy();
  await user.clear(power);
  await user.type(power, "92{Enter}");
  await waitFor(() => expect(textOf(box)).toBe(text("with-vars-unbound")));
  expect(within(form).getByText("This step no longer uses $sst.")).toBeTruthy();
  // The declaration stays (ADR-0008 §2.12: an edit of one block never edits a variable).
  expect(varRow("$sst = 90 %")).toBeTruthy();
});

test("the library's block list marks a pinned end (auto)", async () => {
  install({ trees: { "w-ss": "vars-editor" } });
  const user = userEvent.setup();
  render(<Workouts />);
  await user.click(
    await screen.findByRole("option", { name: /Sweet spot 3x12/ }),
  );
  await waitFor(() =>
    expect(screen.getByText("113 → 238 W (auto)")).toBeTruthy(),
  );
});
