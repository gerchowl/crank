// The MVP walk's selectors (#667, e2e/specs/mvp-selectors.mjs) against the design fixtures. The fixtures mount the
// components the real app renders (fixture.tsx, on the mockIPC backends), so a component change that breaks a
// selector of `just e2e` (macOS, GUI session only) fails here, in CI. This checks only that the selectors resolve to
// the right nodes. What the real core makes them show is the e2e specs' job. The fixtures' device names are the mock's
// (devicesBackend.ts); the walk uses the sim core's.
import { expect, test, type Page } from "@playwright/test";
import * as sel from "../specs/mvp-selectors.mjs";
import { FROZEN } from "./scenarios";

declare global {
  interface Window {
    __fixture: { settled(): Promise<void> };
  }
}

/** Opens a fixture as the harness does (design.pw.ts `open`), without its picks, clicks or audit. */
async function open(page: Page, scenario: string) {
  await page.clock.setFixedTime(new Date(FROZEN));
  await page.goto(`/?scenario=${scenario}`);
  await page.evaluate(() => window.__fixture.settled());
}
/** Exactly one node matches, and it is visible. */
const one = async (page: Page, selector: string) => {
  const at = page.locator(selector);
  await expect(at).toHaveCount(1);
  await expect(at).toBeVisible();
  return at;
};

test("mvp selectors: rail and Today", async ({ page }) => {
  await open(page, "today");
  await expect(await one(page, sel.heading)).toHaveText("Today");
  for (const place of ["Settings", "Workouts", "History"])
    await one(page, sel.rail(place));
});

test("mvp selectors: Settings → Devices, scan and pair", async ({ page }) => {
  await open(page, "devices-empty");
  await one(page, sel.settingsSection("Devices"));
  for (const role of ["Trainer", "Heart-rate strap"]) {
    await expect(await one(page, sel.pairedRow(role))).toContainText(
      "Not paired",
    );
    await expect(page.locator(sel.pairedLine(role))).toHaveCount(0);
  }
  await (await one(page, sel.scanButton)).click();
  await one(page, sel.pairButton("trainer", "Tacx Neo 55624"));
  await (await one(page, sel.pairButton("strap", "HRM-Dual"))).click();
  await one(page, sel.pairedMark("strap", "HRM-Dual"));
  await one(page, sel.pairedLine("Heart-rate strap"));
  // The scan button is one node in both its words.
  await expect(await one(page, sel.scanButton)).toHaveText("Scan again");
});

test("mvp selectors: Settings → Athlete model, Edit FTP and Save", async ({
  page,
}) => {
  await open(page, "settings-athlete");
  await one(page, sel.settingsSection("Athlete model"));
  await expect(await one(page, sel.athleteValue("ftp"))).toHaveText(
    "estimate: 250 W (no test yet)",
  );
  await (await one(page, sel.athleteEdit("FTP"))).click();
  await (await one(page, sel.athleteField("FTP, W"))).fill("300");
  await (await one(page, sel.athleteSave)).click();
  await expect(await one(page, sel.athleteValue("ftp"))).toHaveText(
    "300 W ± 60",
  );
});

test("mvp selectors: both paired", async ({ page }) => {
  await open(page, "devices-paired");
  await (await one(page, sel.scanButton)).click();
  await one(page, sel.pairedMark("trainer", "Tacx Neo 55624"));
  await one(page, sel.pairedMark("strap", "HRM-Dual"));
  await one(page, sel.pairedLine("Trainer"));
  await one(page, sel.pairedLine("Heart-rate strap"));
});

test("mvp selectors: the link chips, their hint and Retry", async ({
  page,
}) => {
  await open(page, "today-links-warming");
  await expect(await one(page, sel.linkChip("trainer"))).toHaveAttribute(
    "data-state",
    "searching",
  );
  await expect(await one(page, sel.linkChip("strap"))).toHaveAttribute(
    "data-state",
    "connecting",
  );
  await expect(page.locator(sel.linkRetry)).toHaveCount(0);
  await open(page, "today-links-not-found");
  await expect(await one(page, sel.linkChip("trainer"))).toHaveAttribute(
    "data-state",
    "not-found",
  );
  await one(page, sel.linkHint("Trainer: is another app using it?"));
  await expect(await one(page, sel.linkRetry)).toHaveText("Retry");
  await open(page, "devices-paired");
  await expect(await one(page, sel.linkChip("trainer"))).toHaveAttribute(
    "data-state",
    "cold",
  );
  await one(page, sel.linkChip("strap"));
});

test("mvp selectors: Workouts, pick and Ride this", async ({ page }) => {
  await open(page, "workouts");
  await (await one(page, sel.workoutOption("Sweet spot 3x12"))).click();
  await expect(await one(page, sel.rideThis)).toBeEnabled();
  for (const role of ["trainer", "strap"] as const)
    await one(page, sel.linkChip(role));
});

test("mvp selectors: New workout, the editor, Save and Back", async ({
  page,
}) => {
  await open(page, "workouts");
  await (await one(page, sel.newWorkout)).click();
  await expect(await one(page, sel.editorChip)).toHaveText("Not saved");
  await expect(await one(page, sel.editorName)).toHaveValue("New workout");
  await one(page, sel.editorText);
  await expect(await one(page, sel.editorButton("Save"))).toBeDisabled();
  await expect(await one(page, sel.editorButton("Ride this"))).toBeDisabled();
  await expect(page.locator(sel.editorButton("Save as new"))).toHaveCount(0);
  // Outline editing (#653): the empty workout's first step, selected, with its form.
  await expect(page.locator(sel.outlineRows)).toHaveCount(0);
  await (await one(page, sel.outlineTool("Add step"))).click();
  await expect(page.locator(sel.outlineRows)).toHaveCount(1);
  await expect(await one(page, sel.outlineSelected)).toBeFocused();
  for (const label of ["Label", "Minutes", "Seconds", "Power"])
    await one(page, sel.blockField(label));
  await one(page, sel.blockApply);
  for (const word of ["Duplicate", "Delete"])
    await one(page, sel.outlineTool(word));
  await (await one(page, sel.backToLibrary)).click();
  // The new step is an unsaved change: leaving asks first.
  await (await one(page, "role=dialog >> role=button[name='Discard']")).click();
  await one(page, sel.newWorkout);
});

test("mvp selectors: variables, an auto ramp's block, Undo (#744)", async ({
  page,
}) => {
  await open(page, "workouts-vars");
  await (
    await one(page, sel.workoutOption("Threshold with variables"))
  ).click();
  await expect(page.locator(sel.libraryBlocks)).toHaveCount(8);
  await expect(page.locator(sel.libraryBlockWatts)).toHaveCount(8);
  await expect(page.locator(sel.libraryBlockWatts).first()).toHaveText(
    "113 → 238 W (auto)",
  );
  await (await one(page, 'role=button[name="Edit"s]')).click();
  await expect(page.locator(sel.varRows)).toHaveCount(3);
  await one(page, sel.outlineRow("On · $on (4:00) · $thr (95 %)"));
  await one(page, sel.outlineRow("Warm-up · 8:00 · ramp 45 % → auto"));
  await (await one(page, sel.varRow("$on = 4:00"))).click();
  await expect(await one(page, sel.varValue)).toHaveValue("4m");
  for (const word of ["Apply", "Inline", "Delete"] as const)
    await one(page, sel.varButton(word, "on"));
  // The step's form and the variable's are told apart.
  await (
    await one(page, sel.outlineRow("On · $on (4:00) · $thr (95 %)"))
  ).click();
  await expect(await one(page, sel.blockField("Power"))).toHaveValue("$thr");
  await one(page, sel.blockApply);
  await expect(await one(page, sel.editorUndo)).toBeDisabled();
});

test("mvp selectors: the Ready sheet", async ({ page }) => {
  await open(page, "ready");
  await one(page, sel.ride);
  await one(page, sel.readySheet("ready"));
  await one(page, sel.readyDevice("trainer", "connected"));
  await one(page, sel.readyDevice("hr", "connected"));
  await expect(await one(page, sel.readyPlan)).toHaveText(
    /^ERG · starts with \d+:\d\d /,
  );
  await expect(await one(page, sel.key("Start"))).toBeEnabled();
  await one(page, sel.key("End"));
  for (const word of ["Pause", "Resume", "Skip block"])
    await expect(page.locator(sel.key(word))).toHaveCount(0);
});

test("mvp selectors: the Ready sheet's rows during a load", async ({
  page,
}) => {
  await open(page, "ready-loading-progress");
  await one(page, sel.readySheet("loading"));
  await one(page, sel.readyDevice("trainer", "searching"));
  await one(page, sel.readyDevice("hr", "lost"));
});

test("mvp selectors: riding, the tiles, the chart, End's dialog", async ({
  page,
}) => {
  await open(page, "ride-work-step");
  for (const word of ["Pause", "Resume", "Skip block", "End"])
    await one(page, sel.key(word));
  await expect(page.locator(sel.key("Start"))).toHaveCount(0);
  await expect(await one(page, sel.stateLine)).toHaveText("Riding");
  await expect(await one(page, sel.slot("target"))).toHaveText(/^\d+$/);
  await expect(await one(page, sel.slot("plan"))).toHaveText(/^Plan \d+ W$/);
  for (const s of ["power", "cadence", "hr"])
    await expect(await one(page, sel.slot(s))).toHaveText(/^\d+$/);
  await expect(await one(page, sel.slot("block"))).toHaveText(
    /· block \d+ of \d+$/,
  );
  await one(page, sel.slot("countdown"));
  for (const name of ["NEO", "HR"] as const)
    await expect(await one(page, sel.pill(name))).toHaveAttribute(
      "data-link",
      /^(ready|connecting|lost|none)$/,
    );
  for (const series of ["power", "hr", "cadence"] as const)
    expect(await page.locator(sel.chart(series)).count()).toBeGreaterThan(0);
  await (await one(page, sel.key("End"))).click();
  await one(page, sel.confirmEnd);
});

test("mvp selectors: paused", async ({ page }) => {
  await open(page, "ride-paused");
  await one(page, sel.banner("paused"));
  await expect(await one(page, sel.stateLine)).toHaveText("Paused");
  await expect(await one(page, sel.slot("target"))).toHaveText("Paused");
  await one(page, `${sel.slot("countdown")}[data-dim]`);
  await expect(await one(page, sel.key("Pause"))).toBeDisabled();
  await expect(await one(page, sel.key("Resume"))).toBeEnabled();
});

test("mvp selectors: a lost trainer, a lost strap, the reconnect", async ({
  page,
}) => {
  await open(page, "ride-trainer-lost");
  await one(page, sel.banner("loss-trainer"));
  await expect(page.locator(sel.banner("loss-hr"))).toHaveCount(0);
  await expect(await one(page, sel.pill("NEO"))).toHaveAttribute(
    "data-link",
    "lost",
  );
  await open(page, "ride-hr-lost");
  await one(page, sel.banner("loss-hr"));
  await expect(page.locator(sel.banner("loss-trainer"))).toHaveCount(0);
  await expect(await one(page, sel.slot("hr"))).toHaveText("—");
  await open(page, "ride-soft-start");
  await expect(await one(page, sel.neoBack)).toHaveText(
    /^NEO back · \d+:\d\d gap$/,
  );
});

test("mvp selectors: the summary", async ({ page }) => {
  await open(page, "review");
  await one(page, sel.summary);
  await expect(await one(page, sel.heading)).toHaveText("Sweet spot 3x12");
  await expect(await one(page, sel.outcome)).toHaveAttribute(
    "data-outcome",
    "finished",
  );
  await expect(await one(page, sel.stat("Duration"))).toHaveText(
    /^\d+:\d\d(:\d\d)?$/,
  );
  await expect(await one(page, sel.stat("Average power"))).toHaveText(
    /^\d+ W$/,
  );
  await expect(await one(page, sel.stat("Average heart rate"))).toHaveText(
    /^\d+ bpm$/,
  );
});

test("mvp selectors: a summary figure below its coverage", async ({ page }) => {
  await open(page, "review-under-a-minute");
  await expect(await one(page, sel.stat("Average power"))).toHaveText("—");
  await expect(await one(page, sel.statWhy("Average power"))).toHaveText(
    /^power for \d+:\d\d of \d+:\d\d$/,
  );
  await expect(page.locator(sel.statWhy("Average heart rate"))).toHaveCount(0);
});

test("mvp selectors: History's rides", async ({ page }) => {
  await open(page, "history");
  await expect(await one(page, sel.heading)).toHaveText("History");
  expect(await page.locator(sel.historyRows).count()).toBeGreaterThan(1);
  await expect(
    await one(page, sel.reviewButton("Sweet spot 3x12")),
  ).toHaveAttribute("aria-label", /, Finished, \d+:\d\d(:\d\d)?$/);
});
