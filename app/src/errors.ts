// Errors in rider language (DESIGN §5.10, #829, #797; P6): the one table from a refused command's typed code, and what
// the rider was doing, to the words the rider reads. Views branch on `ApiError.code`, never on `message` (ADR-0001
// §4.4), and never show the message: per ADR-0001's amendment for #829 it is the log's, written by
// commands.rs `logged`. The one exception is `invalid_input`, whose message is the core's reason about the rider's own
// input. Every entry says what happened, then what to do; a view adds only its heading and a Retry or Dismiss button.
import type { ApiError, ErrorCode } from "./bindings";

/** What the rider was doing when the command was refused: it picks the sentence (DESIGN §5.10). */
export type Doing =
  /** Reading saved data: a list or an item (rides, workouts, a workout, a ride, the athlete model). */
  | "read"
  /** Changing saved data. */
  | "save"
  /** Loading a ride (`ride_load`). */
  | "load"
  /** A ride command: Start, Pause, Resume, Skip, End. */
  | "ride"
  /** Opening the live data (`ui_open`); the watchdog asks again every 2 s. */
  | "live";

/** What the rider reads: what happened, then what to do (`null` when there is nothing to do). */
export interface RiderError {
  said: string;
  todo: string | null;
}

const RETRY = "Try again, or restart crank.";

/** The macOS path to the Bluetooth grant (ADR-0002 §8): the one manual step. */
export const PERMISSION_STEPS =
  "Open System Settings → Privacy & Security → Bluetooth → crank, allow it, then try again.";

type Row = { default: RiderError } & Partial<Record<Doing, RiderError>>;
const say = (said: string, todo: string | null = null): RiderError => ({
  said,
  todo,
});

/**
 * The table of DESIGN §5.10, one row per code (exhaustive: a new code fails to compile until it has its words). A
 * missing column uses the row's default. `invalid_input` is not here: its words are the core's message.
 */
const TABLE: Record<Exclude<ErrorCode, "invalid_input">, Row> = {
  storage: {
    default: say("crank could not read or save its data.", RETRY),
    read: say("crank could not read its saved data.", RETRY),
    save: say("crank could not save the change.", RETRY),
    load: say(
      "crank could not read its ride settings, so the ride did not load.",
      RETRY,
    ),
    ride: say("crank could not save the ride, so it did not start.", RETRY),
    live: say(
      "crank could not read your paired devices.",
      "It tries again every 2 s; restart crank if this lasts.",
    ),
  },
  engine_unresponsive: {
    default: say("The ride is not responding.", "End still ends it."),
    load: say("The ride did not load in time.", "Try again."),
  },
  internal: { default: say("Something went wrong inside crank.", RETRY) },
  upstream: {
    default: say("An online service did not answer.", "Try again later."),
  },
  device_unavailable: {
    default: say(
      "The trainer is not connected.",
      "Check it is on and paired in Settings → Devices, then try again.",
    ),
    ride: say(
      "The trainer is not connected yet.",
      "Wait until it connects, then try again.",
    ),
  },
  permission_denied: {
    default: say("crank may not use Bluetooth.", PERMISSION_STEPS),
  },
  conflict: {
    default: say("Not possible right now."),
    // A ride in progress, a quit under way, or a later load that replaced this one (core.rs `Core::ride_load`).
    load: say(
      "The ride could not be loaded right now.",
      "If another ride is running, end it first, then try again.",
    ),
    ride: say("Not possible at this point of the ride."),
    live: say(
      "Too many crank windows are open.",
      "Close one; it tries again every 2 s.",
    ),
  },
  not_found: {
    default: say("It is no longer there."),
    read: say("It is no longer in the library."),
    load: say("This workout is no longer in the library.", "Pick another."),
  },
};

/** The rider's words for a refusal while doing `doing` (DESIGN §5.10). */
export function riderError(error: ApiError, doing?: Doing): RiderError {
  if (error.code === "invalid_input") return say(error.message);
  const row = TABLE[error.code];
  return (doing && row[doing]) ?? row.default;
}

/** The same as one line: what happened, then what to do. */
export function riderText(error: ApiError, doing?: Doing): string {
  const { said, todo } = riderError(error, doing);
  return todo === null ? said : `${said} ${todo}`;
}

/** A workout the library lists but cannot compile (#793, #797; DESIGN §5.7, §5.10): the reason is logged, not shown. */
export const DOES_NOT_OPEN = say(
  "This workout does not open in this version of crank.",
  "Delete it; your rides of it stay in History.",
);

/** What Settings → Devices tells the rider about a failed command (DESIGN §5.9, §5.10). */
export interface DeviceNotice {
  title: string;
  body: string;
  /** The notice offers "Try again" (it re-runs the scan). */
  retry?: boolean;
}

/**
 * Settings → Devices' rows of the table. `not_found` has no case: the only command that can answer it is forget, and
 * the view treats that as success.
 */
export function deviceNotice(
  error: ApiError,
  during: "load" | "scan" | "pair" | "forget",
  what: string,
): DeviceNotice {
  switch (error.code) {
    case "permission_denied":
      return {
        title: "Bluetooth access is denied",
        body: PERMISSION_STEPS,
        retry: true,
      };
    case "device_unavailable":
      // A scan only fails this way when the adapter is missing or off. A failed connect says nothing more than
      // that: the core has no distinct signal for a trainer held by another app (#314), so the hint is hedged.
      return during === "scan"
        ? {
            title: "Bluetooth off",
            body: "Turn Bluetooth on in Control Center or System Settings → Bluetooth, then try again.",
            retry: true,
          }
        : {
            title: `Could not connect to ${what}`,
            body: "It may be out of range or asleep, or another app may be connected to it: a trainer takes one connection at a time. Close other apps that use it, then try again.",
          };
    case "conflict":
      return {
        title: "A ride is loaded",
        body: "End the ride before changing devices: it holds the Bluetooth connection.",
      };
    case "storage":
      // The pairings live in the local database; the core reads it first on scan and forget, and writes it last on pair.
      // A pair can fail after the row was written (core.rs `device_pair` (~1170)), so the wording does not say what
      // was stored: the list shows the truth, the snapshot channel's pairings.
      return during === "pair"
        ? {
            title: `Could not save the pairing of ${what}`,
            body: "It connected, but crank could not save the pairing. Check the list below for what is paired.",
          }
        : {
            title:
              during === "load"
                ? `Could not load ${what}`
                : `Could not ${during} ${what}: the pairing store failed`,
            body: RETRY,
            retry: during === "scan",
          };
    default:
      return { title: `Could not ${during} ${what}`, body: riderText(error) };
  }
}
