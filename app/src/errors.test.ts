// The rider-language table (DESIGN §5.10, #829, #797): every code reads in the rider's words, says what happened and
// (where there is something to do) what to do, and never carries the core's message, `invalid_input` excepted.
import { describe, expect, test } from "vitest";
import type { ApiError, ErrorCode } from "./bindings";
import { deviceNotice, riderError, riderText, type Doing } from "./errors";

const CODES: ErrorCode[] = [
  "invalid_input",
  "not_found",
  "conflict",
  "device_unavailable",
  "permission_denied",
  "upstream",
  "storage",
  "internal",
  "engine_unresponsive",
];
const DOINGS: (Doing | undefined)[] = [
  undefined,
  "read",
  "save",
  "load",
  "ride",
  "live",
];
/** Technical text of the kind the core sends (#829's screenshots, #797's chain). */
const RAW = [
  "database is locked",
  "disk I/O error",
  "cannot open the record",
  "stored workout \"w\" does not compile: workout does not compile: Resolve: Unknown variable '$gone'",
];
const err = (code: ErrorCode, message: string): ApiError => ({
  code,
  message,
});

describe("riderError (DESIGN §5.10)", () => {
  test("every code but invalid_input, while doing anything, hides the core's message and says what happened", () => {
    for (const code of CODES.filter((c) => c !== "invalid_input"))
      for (const doing of DOINGS)
        for (const raw of RAW) {
          const text = riderText(err(code, raw), doing);
          expect(text).not.toContain(raw);
          const { said } = riderError(err(code, raw), doing);
          // A sentence: capital or "crank" first, a full stop last.
          expect(said).toMatch(/^(crank |[A-Z]).*\.$/);
        }
  });

  test("invalid_input is the core's reason about the rider's own input, shown as it is", () => {
    expect(
      riderText(err("invalid_input", "Give the workout a name to save it.")),
    ).toBe("Give the workout a name to save it.");
  });

  test("#829's store errors say what happened and what to do, not the store's words", () => {
    expect(riderText(err("storage", "database is locked"), "read")).toBe(
      "crank could not read its saved data. Try again, or restart crank.",
    );
    expect(riderText(err("storage", "cannot open the record"), "ride")).toBe(
      "crank could not save the ride, so it did not start. Try again, or restart crank.",
    );
    expect(riderText(err("storage", "disk I/O error"), "live")).toBe(
      "crank could not read your paired devices. It tries again every 2 s; restart crank if this lasts.",
    );
  });

  test("an engine that does not answer: End still ends the ride; a load it did not take can be tried again", () => {
    expect(riderError(err("engine_unresponsive", "x"), "ride")).toEqual({
      said: "The ride is not responding.",
      todo: "End still ends it.",
    });
    expect(riderText(err("engine_unresponsive", "x"), "load")).toBe(
      "The ride did not load in time. Try again.",
    );
  });

  test("a column the row leaves out falls back to the row's default", () => {
    expect(riderText(err("internal", "x"), "live")).toBe(
      riderText(err("internal", "x")),
    );
  });
});

describe("deviceNotice (Settings → Devices, DESIGN §5.9, §5.10)", () => {
  test("a store failure never shows the store's words", () => {
    for (const during of ["load", "scan", "pair", "forget"] as const) {
      const n = deviceNotice(err("storage", "disk is full"), during, "trainer");
      expect(`${n.title} ${n.body}`).not.toContain("disk is full");
    }
    expect(
      deviceNotice(err("storage", "disk is full"), "pair", "Tacx Neo").body,
    ).toBe(
      "It connected, but crank could not save the pairing. Check the list below for what is paired.",
    );
  });

  test("a code with no row of its own reads as the table's default, not the core's text", () => {
    const n = deviceNotice(err("internal", "keeper gone"), "scan", "devices");
    expect(n.title).toBe("Could not scan devices");
    expect(n.body).toBe(
      "Something went wrong inside crank. Try again, or restart crank.",
    );
  });
});
