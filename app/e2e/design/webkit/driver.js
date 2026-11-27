// The in-page half of the WKWebView run (#630, runner.swift): the body of an async function called with `job` (a
// scenario of scenarios.ts), `audit` (layout-audit.js's source) and `opts`. It opens the fixture's state as design.pw.ts
// `open` does (picks, clicks, rows, fills, after, scrollTo, each followed by `settled()`), then returns the audit's result as JSON.
/* global job, audit, opts -- the async function's arguments (runner.swift `callAsyncJavaScript`). */
const until = async (what, ok) => {
  for (let t = 0; t < 200; t++) {
    const v = ok();
    if (v) return v;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`timed out waiting for ${what}`);
};
// An element's accessible name in the accname order Playwright's `getByRole` follows (#766): `aria-labelledby`'s
// targets, else `aria-label`, else its native `<label>`s, else its own text. A box named by `aria-label` inside a
// `<label>` (Settings → Athlete's "FTP, W", whose label text is the unit) is named by the attribute, not the label.
const text = (e) => e.textContent.trim();
const accessibleName = (e) => {
  const by = e.getAttribute("aria-labelledby");
  if (by)
    return by
      .split(/\s+/)
      .map((id) => document.getElementById(id))
      .filter(Boolean)
      .map(text)
      .join(" ");
  const label = e.getAttribute("aria-label")?.trim();
  if (label) return label;
  const labels = [...(e.labels ?? [])].map(text).join(" ");
  return labels || text(e);
};
// By accessible name, as Playwright's `getByRole(role, { name })`: a case-insensitive substring of the name.
const named = (selector, name) =>
  [...document.querySelectorAll(selector)].find((e) =>
    accessibleName(e).toLowerCase().includes(name.toLowerCase()),
  );
await until("the fixture", () => window.__fixture);
await window.__fixture.settled();
const press = async (selector, names) => {
  for (const name of names) {
    (await until(name, () => named(selector, name))).click();
    await window.__fixture.settled();
  }
};
await press("[role=option]", job.picks ?? []);
await press("button", job.clicks ?? []);
await press("[role=option]", job.rows ?? []);
// Fills as Playwright's `fill`. A text box is found by its accessible name, as `getByRole("textbox", { name })`. An
// input gets its own value setter (React tracks the value it last rendered), then one input event; the DSL text
// (CodeMirror's contenteditable, ADR-0011 §2.1) gets its content selected and replaced by `insertText`, the editing
// command a paste or a keystroke runs, which CodeMirror reads back from the DOM as it reads typing.
for (const f of job.fills ?? []) {
  const box = await until(f.label, () =>
    named("textarea, input, [contenteditable=true]", f.label),
  );
  if (box.isContentEditable) {
    box.focus();
    document.execCommand("selectAll");
    document.execCommand("insertText", false, f.text);
  } else {
    const proto = Object.getPrototypeOf(box);
    Object.getOwnPropertyDescriptor(proto, "value").set.call(box, f.text);
    box.dispatchEvent(new Event("input", { bubbles: true }));
  }
  await window.__fixture.settled();
}
await press("button", job.after ?? []);
if (job.scrollTo) {
  document.querySelector(job.scrollTo)?.scrollIntoView({ block: "nearest" });
  await window.__fixture.settled();
}
(0, eval)(audit);
return JSON.stringify(window.__layoutAudit({ ...opts, full: true }));
