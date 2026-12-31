# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Releases are cut as described in [RELEASING.md](RELEASING.md); add entries under `## Unreleased`.

## Unreleased

### Added

- The rider's ERG intensity ± in the engine (DESIGN §5.2, ADR-0002 §7 item 1, owner ruling 2026-12-30):
  `EngineCmd::Intensity(Up | Down)`, `Core::ride_intensity` and the Tauri command `ride_intensity` (`"up"` / `"down"`)
  move a cumulative offset in 5 % steps from −50 % to +25 % of the planned target. It is added to the coach's change
  and clamped to the health cap and the trainer's range, and taken from Start to End in any state (paused, released,
  free block, reconnecting); it applies when ERG next applies and carries across blocks. Before Start it is refused
  (`conflict`), on an assessment too (`intensity_not_allowed`), and a press past a bound changes nothing
  (`intensity_at_bound`). A press is a 5 s settle discontinuity (§7.8 b). The ride status streams it as `riderPct`,
  and the record now writes `adj_rider_pct` (0 since #717) with `target_w` the adjusted target. `RideSetup` gains
  `assessment`. No ride-screen control yet (#830) ([#761](https://github.com/gerchowl/crank/issues/761))
- Ranged repeats in the workout language, domain part (ADR-0010, 1 of 5): `3..10x[hr>=170, !last](…)` rides 3 to 10
  reps ending on a heart-rate condition. The parser and printer read and write it (`$lo..$hi x[hr>=$hrv]` with
  variables), with four new errors (`RangeWithoutTrigger`, `TriggerWithoutRange`, `DuplicateTrigger`,
  `InvalidRepRange`); the tree gains `RepeatNode.until`. The compiler expands a ranged set to its maximum, so every
  gate checks the worst case, marks the reps a ride may drop (`FlatBlock.ranged`, `CompiledWorkout.ranged_groups`),
  and gives the length and TSS as ranges (`total_range_s`; `tss_range`, the shortest and longest plans' TSS
  sorted, which is not a bound on counts in between). New errors: `PinAcrossRangedRep`,
  `TriggerOutsideRange`, `TriggerNotWatched`. Stored workouts and ride snapshots read unchanged. A ranged set still
  rides all its reps until the engine evaluates the condition (#748)
  ([#746](https://github.com/gerchowl/crank/issues/746))
- The ranged-repeat evaluator `crank_domain::workout::until` (ADR-0010 §2.4, §2.5, §2.7; 2 of 5): a pure state
  machine per ranged-set instance, fed one second at a time, that latches the `hr>=N` trigger after 5 consecutive
  watched riding seconds (work blocks of reps `min` and later) with a valid HR; a NaN, paused or rest second resets
  the hold, adjacent work blocks keep it. At each decision point (the end of a rep, or under `!last` the start of its
  last child, `DecisionPoints`) it gives `Continue` or `End` with `condition_met`, `max_reached` or `signal_lost`
  (no valid HR in the ride's last 10 riding seconds, wherever the set began, or the engine's HR loss, from rep `min`
  on). `hr_valid` and `HrLoss` are shared with #224's
  `hr<` step end. The engine wiring is #748 ([#747](https://github.com/gerchowl/crank/issues/747))
- HIL check 11d, `hil_fec check11d` (ADR-0002 §6.1.6, step 2 of #801): with the trainer plugged in and the rider at
  ERG 150 W, the harness turns the host's Bluetooth off (`blueutil`, now in the macOS devShell) for 2, 5, 15 and 40 s,
  reconnects, runs the §6.1.1 observe step itself, records 3 s with no write and whether a page-54 request overwrites
  page 71, and judges the §6.1.2 predicate live; the rider answers whether the resistance held. It refuses to start
  without `blueutil`, and switches Bluetooth on again however a run ends. `hil_fec decide11d` applies the
  `T_gap_max` rule across the runs. The predicate is `crank_engine::erg::resume::evaluate`, for the engine's observed
  resume (#807) to use ([#806](https://github.com/gerchowl/crank/issues/806))

- The FE-C connect sequence observes the trainer before writing anything (ADR-0002 §6.1.1, step 1 of #801): it requests
  page 71 (a page-70 request, sent at most three times, 0.3 s apart) and collects page 25 for at most 0.9 s, before
  page 55 and the page-54 request, and reports the result as `TrainerEvent::ConnectEcho { echo, samples }` just before
  `Link(Ready)` (`echo: None` after three unanswered requests). `TrainerSample` gains `fe_state` (page 16 and page 25
  FE state). A connect takes up to 0.9 s longer; the engine ignores the report until the observed resume (#807)
  ([#805](https://github.com/gerchowl/crank/issues/805))
- The workout editor shows and edits variables and auto ramps (ADR-0008 §2.5, §2.12, DESIGN §5.7): the outline's
  first rows are the declarations under a Variables heading ("$thr = 95 %", "$rest = $on / 2 · 2:00"), a bound field
  reads "On · $on (4:00) · $thr (95 %)" and an auto ramp "ramp auto → 75 %"; a variable's form edits its value (one
  undo step through the core; a value the core does not read is refused in the form, nothing changed), inlines it or
  deletes it (refused while used:
  "$on is used by 2 blocks and 1 declaration ($rest)"); a number written over a bound value unbinds that block only
  ("This step no longer uses $thr."); a ramp end in the step's form takes `auto`; the library's block list writes every
  block in whole watts, a ramp "110 → 175 W", with "(auto)" after a pinned end ("113 → 238 W (auto)"); a declaration
  whose value no literal can write shows "—" and never refuses the workout. The compiled view carries each declaration's value (`vars`) and
  each block's `pinnedFrom` / `pinnedTo`; the new `inline_var` command inlines one variable. An AI rewrite's proposal
  keeps references to declared variables and cannot change a declaration (`editor/model.ts` `proposal`, for #112)
  ([#744](https://github.com/gerchowl/crank/issues/744))
- Workout DSL auto ramps (ADR-0008 §2.1–§2.5): `ramp auto-75%`, `ramp 45%-auto` and `ramp auto-auto` pin an end to
  the block next to it on the ridden timeline, worked out for each occurrence with repeats, progression and `!last`
  applied (a pinned start takes the previous block's end power, a pinned end the next block's start power). Pinning to
  nothing, to a `free` or heart-rate block, or to another `auto` end (two ramps facing, or one ramp facing itself across
  a repeat) is an error issue on the ramp (`AutoRampNoNeighbour`, `AutoRampUnplannedNeighbour`, `AutoRampFacing`,
  `AutoRampNotPinned`), reported once per node. A pinned ramp is never progressed and its phase depends only on its
  number ends. Compiled blocks carry `pinned_from` / `pinned_to`, omitted when false, so stored snapshots are unchanged;
  `auto` outside a ramp is the parse error `AutoOutsideRamp` ([#743](https://github.com/gerchowl/crank/issues/743))
- The post-ride analysis executor (ADR-0009 §2.2, issue 7): migration 0006 adds `ride_analysis` (the whole analysis
  per ride, `ok` or `failed` with the error), the narrow projections `ride_metric`, `ride_mmp` (both MMP curves),
  `ride_zone_time` and `ride_hist`, and `athlete_baseline`. The desktop core analyses a ride when it ends (also by
  force, and a ride crash recovery closed), on `analysis_rerun`, and as a backfill at start of every ride with no
  analysis or one of an older `ANALYSIS_VERSION`, newest first; the backfill waits while a ride is loaded. One ride's
  derived rows and its `lap` rows are replaced in one transaction. Only an unreadable record or a panic fails a ride,
  which is retried only by a version bump or a rerun. HR at power, the usual HR-recovery τ and the 90-day power and HR
  distributions are recomputed after analyses. New commands `ride_analysis` (`pending` while queued) and
  `analysis_rerun` ([#719](https://github.com/gerchowl/crank/issues/719))
- Ride analysis in the domain (ADR-0009 §2.2.1, §2.3, issue 6): `crank_domain::analysis::analyse` computes every
  metric of §2.3.1.2 from a ride's record, compiled blocks and athlete snapshot (work, kJ/kg, average power, NP, IF,
  TSS, VI, distance, the MMP curve and a separate self-paced curve, W′bal minimum, kJ above CP, power and HR time in
  zone, HR average and 5 s peak, fixed-bin histograms, EF, aerobic decoupling, cadence average and drift, on target,
  durability, the ride category) and the per-block intervals. Gaps and pauses follow §2.3.1.1: no rolling window
  spans a gap or a pause, each metric has its coverage minimum, and a metric that cannot be computed is `invalid` with
  its reason while the rest are computed. The self-paced rule reads the record version. `cp_fit` (the CP/W′ least
  squares of §2.2.4) and `load_trend` (CTL/ATL/TSB) are the set-level models. `ANALYSIS_VERSION` is pinned by a golden
  fixture (`just analysis-fixture` regenerates it after a bump). HR recoveries follow in #768
  ([#718](https://github.com/gerchowl/crank/issues/718))
- Record version 2 (ADR-0009 §2.3.2): every ride second now records `target_w` (the controlled target the rider was
  given, NaN outside ERG), `compliance` (the second's class: no target, within, below, above, settling, released until
  its re-engage settles, paused, suspect, not following, and the new class 9, no 3 s power), `adj_rider_pct` and
  `adj_coach_pct` (0 until the rider ± #761 and coach changes #248 exist) and `block_end` (completed, skipped, stopped,
  on the block's last riding second), and the ride its `end_cause` (`completed`, `rider_end`, `forced`, `recovered`;
  `safety` is stored but written by no path yet, #762) and `record_version = 2`. `Store::record` reads a ride's whole
  record and `crank_engine::decode_record` decodes both versions; a version-1 ride decodes unchanged. The domain's
  `interval_stats` is the one definition of an interval's statistics, tied to the live lap statistics by a test
  ([#717](https://github.com/gerchowl/crank/issues/717))
- Settings → Athlete model (ADR-0009 §2.1.3, DESIGN §5.9): every parameter with its value ± sd, where it came from in
  words and when, its age and a stale mark after 6 weeks; Edit (a value and an optional ±, Save, Cancel; the core's
  refusal stays in the open draft), History with Use this value, and Clear back to the estimate or to Not set. The
  suggested values are listed at the top (Accept and Dismiss come with #753). A prior reads "estimate: 250 W (no test
  yet)" and an unknown value "Not set", never 0. The ride's HR zone now reads the loaded ride's frozen snapshot, never
  Settings, so a change reaches the next ride; the MVP walk types in an FTP and rides its targets
  ([#716](https://github.com/gerchowl/crank/issues/716))
- The core reads and writes the athlete model (ADR-0009 §2.1.3, §2.1.4): the commands `athlete_model`, `athlete_set`
  (a typed-in value, by default ± 20 %), `athlete_history`, `athlete_revert` and `athlete_clear`, each refusing what the
  model refuses (`InvalidInput`: bounds, LTHR at or above HR max, a non-finite value, an unknown parameter, a revert to
  a prior or cleared row; `NotFound`), and each superseding the parameter's open proposals. `ride_load` freezes the
  model once: the workout compiles at its FTP, and the same snapshot reaches the engine (`RideSetup.athlete`, CP and W′
  for #243), the ride's plan (`RidePlan.athlete`) and the record (`ride.athlete_json`), so a change in Settings never
  reaches a loaded ride. The 250 W `FTP_W` constant is gone: the library, the editor's previews and a new workout use
  the model's current FTP, and the compiled summary says which ("At FTP 250 W", `CompiledView.ftpW`)
  ([#715](https://github.com/gerchowl/crank/issues/715))
- Workout DSL variables (ADR-0008 §2.6–§2.11, §2.14, §2.15): `$name = expr` declarations before the first block, with
  `+ - * /`, parentheses and unary minus evaluated exactly (`Ratio<i128>`, `num-rational`) and rounded once at each
  use; a block uses a variable by name in a duration, `hr<` bound, `%`/`w` target, range or ramp end (`$lo-80%`,
  `ramp $a-$b`), repeat count (`$sets x(…)`) or progression (`[+$p]`). The tree keeps names (`Num` = a number or
  `{ "var": name }`, `Workout.vars`), `parse_dsl` returns a `DslDoc { vars, nodes }`, `print_dsl` takes the
  declarations, and `compile_workout` resolves them first (`resolve_vars`, refusing a directly built tree as
  `CompileError::Resolve`). Every parse error carries its kind and UTF-16 span; 100 declarations, expression depth 32
  and 32-character names are the bounds. Texts without variables parse and print exactly as before. A declaration's
  literal prints exactly (`0.0004%` stays `0.0004%`); a labelled declaration is its own error. Declarations, used or
  not, are kept end to end: `WorkoutDraft.vars`, `print_dsl(vars, nodes)`, library save and load, and the editor's
  text and outline edits. The editor shows a bound field by its `$name`; editing declarations themselves is #744
  ([#742](https://github.com/gerchowl/crank/issues/742))
- `crank-domain` holds the athlete model (ADR-0009 §2.1.1, §2.1.2, §2.1.4): the eight parameters, append-only
  estimates with their source, the plausibility bounds (refused, never clamped; LTHR below a measured HR max), the
  named priors (FTP 250 W ± 25 %, CP, W′ 20 kJ ± 30 %, Tanaka HR max ± 10 bpm) and the self-report sd by origin, and the
  ride's `AthleteSnapshot` resolved from the newest row per parameter, with unset parameters unset, never 0
  ([#713](https://github.com/gerchowl/crank/issues/713)). The heart-rate zone tables (Friel's seven % LTHR zones, five
  % HR max zones) move into `crank-domain`; the snapshot's HR zone never reads a prior HR max
  ([#645](https://github.com/gerchowl/crank/issues/645))
- Workout editor: edit the tree from the outline (#653, DESIGN §5.7 "Outline editing"): a toolbar (Add step, Duplicate,
  Wrap in repeat, Unwrap, Move up, Move down, Delete) and the selected node's form (label, duration, power: flat, watts,
  range or ramp ends; a repeat's label and count). Each edit is printed and read back by the core and committed with its
  canonical text as one undo step; one the core refuses (a 0 s step, a negative target) changes nothing and shows the
  core's message. Keyboard: an APG toolbar before the outline, focus on the edited row. The MVP walk builds its workout
  from the outline ([#653](https://github.com/gerchowl/crank/issues/653))
- The store keeps the athlete model (ADR-0009 §2.5): migration 0005 turns `athlete_estimate` into an append-only
  history (existing rows kept as method `legacy`, the profile's weight moved in as a typed-in value), adds proposals
  (`athlete_proposal`, deleted with their ride) and the ride's snapshot, kind (back-filled), end cause and record
  version columns, and a check-in's "unwell". Estimates are written only through `EstimateOrigin` and only when the
  domain accepts them; a typed-in, reverted, cleared, onboarding or imported value supersedes the parameter's open
  proposals, and accepting a proposal raised before its parameter's current value is refused. New rides record their
  kind by the back-fill rule until #705's `RideKind` writes it ([#714](https://github.com/gerchowl/crank/issues/714)).
  Migration 0005 never aborts on an old row: a ride whose workout is not valid JSON is a workout, and a legacy
  estimate (or profile weight) it cannot hold is kept aside in `athlete_estimate_skipped` with its reason; a stored
  athlete row that does not decode is a storage error (`CorruptAthlete`), not invalid input
  ([#739](https://github.com/gerchowl/crank/issues/739))
- Workouts save (#110, DESIGN §5.7): **New workout** opens the editor on an empty workout; the editor has a name box,
  **Save** and **Save as new**, which store the workout in the library (the store's `workout` table), and **Ride this**,
  which rides the saved workout by its id (#643: no draft riding). Leaving the editor (Back or the rail) or riding with
  unsaved changes asks Save / Discard / Cancel. Built-in workouts are read-only (Duplicate & edit makes the rider's own
  copy); the rider's own have **Edit** and **Delete** (after a confirmation; their rides stay in History). New commands
  `workout_new`, `workout_save` (refuses a blank or long name, a built-in's id, a tree that does not compile and an
  error-severity issue) and `workout_delete`; `WorkoutSummary` and `WorkoutDetail` carry `builtin`. The MVP walk writes,
  saves and rides its own workout, and finds it in the library after the relaunch
  ([#110](https://github.com/gerchowl/crank/issues/110))
- Link chips show each paired device's connection (ADR-0002 §5.1.4): on Today, Workouts (under Ride this) and Settings →
  Devices, "searching…", "connecting…", "ready", "not found" (with "is another app using it?" for the trainer and "keeps
  looking" for the strap), or the ride's "connected" / "lost" while a ride holds the device, read from the snapshot
  channel; Today and Workouts offer Retry while a device is not found and no ride is loaded (a strap that missed the
  load says "the ride runs without it"); Retry while a ride is loaded no longer counts as Ready-sheet input for
  `T_abandon`. The Ready sheet's device rows show each device's phase while the load connects instead of
  "checking…". The e2e build adds the `sim_latency` test hook, and the MVP walk
  checks the chips' connect phases, a trainer that is not found, the losses of step 7 (on the ride's device pill) and the
  chips after the ride ([#681](https://github.com/gerchowl/crank/issues/681))
- The app tells the link keeper when a ride is likely (ADR-0002 §5.1.2), so it can connect the trainer and strap
  before "Ride this": Today, Workouts and the Ready sheet report `Likely` (the Ready sheet over a load in flight holds
  without input), Settings → Devices releases the devices for pairing, other views start the idle cool-down, losing
  focus starts the 60 s background grace and hiding the window releases at once; rider input on a warm view refreshes
  the intent at most once per 30 s ([#680](https://github.com/gerchowl/crank/issues/680))
- On macOS the app lets go of the trainer and strap when the Mac is about to sleep (ADR-0002 §5.1.3): the
  sleep observer sends `Release(Sleep)`, which releases the links held before a ride and discards a loaded ride that
  has not started; a started ride is untouched ([#679](https://github.com/gerchowl/crank/issues/679))
- The start screen plays F · Spin-up in full once per version (BRAND.md §Start screen, DESIGN §12): the app now paints
  the brand's launch motion, and on the first launch after an install or update the hand-off waits until it is at
  rest (1080 ms); later launches hand off the moment the core is ready. "Seen" is kept in the app's local settings,
  not the store. Reduced motion is never held, "Try again" never restarts the motion, and a failed boot shows its
  alert at once. The build's version string (`0.2.0-rc.1 · 7516045`, `-dirty` for a dirty tree) is at the start
  screen's bottom right and in the window title (DESIGN §5.9), fixed at build time from the workspace version and the
  flake's rev (`CRANK_BUILD_REV`, set on the packages only, so the checks stay cached); the release workflow checks the
  rc binary carries exactly `<version> · <rev>`
  ([#552](https://github.com/gerchowl/crank/issues/552))
- The heart-rate zone beside the live HR on the ride screen (DESIGN §18.3 "Heart-rate zone"): Friel's seven bike
  zones with an LTHR, five zones of % HR max without, none with neither; Settings → Athlete model lists both
  references and, with neither known, says the ride shows no zone. LTHR joins the athlete model's inputs
  (`spec/ONBOARDING.md` §3); nothing sets the references until Settings → Athlete model (#113)
  ([#586](https://github.com/gerchowl/crank/issues/586))
- Workout editor (DESIGN §5.7, §16.3 as amended for direction A): "Duplicate & edit" on a library workout opens a
  copy in the editor, with the profile, an outline and the DSL text as three synced views over one pure model
  (`app/src/editor/model.ts`) plus the compiled summary. The core parses and compiles every edit. A text that does
  not parse shows its problem with line and column and leaves the saved tree alone. Undo and redo span all three
  views by button and, only while focus is inside the editor, by Cmd/Ctrl+Z and Shift+Cmd/Ctrl+Z (§5.9's one
  exception); a burst of typing is one undo step (a 500 ms pause ends it) and the history keeps 100 steps. The outline
  is read-only for now (#653). The draft lives in memory; saving is #110 and riding a draft is #643
  ([#111](https://github.com/gerchowl/crank/issues/111))
- Workout editor commands, no UI yet (ADR-0001 §4, DESIGN §5.7): `parse_dsl` (the tree with fresh core-owned node
  ids, or the problem with its span: a text that does not parse is an answer, not an error), `print_dsl` (canonical
  text) and `compile_workout` (a draft's compiled view; `invalid_input` past the compiler's bounds). The app's test
  backends answer them only from the core's own answers (`crates/crank-core/tests/fixtures/editor.json`, `just
  editor-fixture`) ([#111](https://github.com/gerchowl/crank/issues/111))
- Route store, no commands yet (ADR-0005 §2.1, R3 store half): migration `0004_route.sql` adds the `route` table (points as
  versioned little-endian columns, absent values as one canonical NaN, so a route round-trips bit for bit; the
  imported file's bytes, name and SHA-256) and the `ride` columns `route_id` (`ON DELETE SET NULL`, so deleting a
  route keeps its rides), `speed_source` and `route_json`; `Store::put_route`, `route`, `routes`, `route_original`
  and `delete_route` ([#541](https://github.com/gerchowl/crank/issues/541))
- The core's snapshot channel beside the ride stream and the link channel (ADR-0001 §4.3, step 3a of #598):
  `ui_open`/`ui_ack` and `UiFrame` (the full state, one source per device, and up to 256 points per series from the
  channel's cursor, ≤ 32 KB), ack window 1, ≤ 10 Hz, a 1 s heartbeat, a backfill from index 0 for a new channel, and a
  lifecycle by channel id; the engine appends the display series (power 4 Hz, cadence and heart rate 2 Hz). The app
  does not use it yet (#598) ([#598](https://github.com/gerchowl/crank/issues/598))
- Route model and import, no UI or store yet (ADR-0005 §2.1, §2.2.1–2.2.2, §2.2.4–2.2.5): `crank_domain::route`
  types, a hardened GPX 1.0/1.1 reader (`quick-xml`; a DOCTYPE, any entity but XML's five and nesting deeper than 32
  are refused, every element must stand where the GPX XSD content model puts it, and everything inside `<extensions>`
  is skipped whatever its namespace, so Strava's unprefixed `<power>` imports), the §2.2.4 limits and the
  missing-elevation rules with an import report, multi-track files listing their tracks, and grade-profile text
  (`2km 3%, 3x(0.4km 12% cobbles, 0.6km 2%)`) with a canonical printer
  ([#539](https://github.com/gerchowl/crank/issues/539))
- ESLint design rules in `pnpm -C app lint` (DESIGN §18.7 rules 1, 2, 4 and 7): Lucide-only icons (`lucide-react` 1.62.0), no raw
  `<svg>` outside `src/icons/`, no literal colours or px in `style={{}}`, `eslint-plugin-jsx-a11y` recommended; a `<Num>`
  component for live numbers; the Feather MIT text in `NOTICE`
  ([#455](https://github.com/gerchowl/crank/issues/455))
- Bug-report log tail (no UI yet): the last 200 of vigil's OTLP records, each reduced to its timestamp, level, module,
  event name and typed allowlisted fields; messages and error text are never included, and identifier fields (names,
  serials, addresses, ids, paths) become placeholders by key; a privacy pinning test salts every leak spelling of #482
  ([#508](https://github.com/gerchowl/crank/issues/508))
- Ready sheet in direction A (DESIGN §5.4): before Start the ride screen's traces column states whether the ride can
  start (loading, connecting, ready, trainer missing, strap missing, a refused Start) with one row per device, the mode
  and how the ride starts; Start is disabled while the trainer link is connecting or lost, and focused once it can be
  pressed. Six design fixtures (`ready*`) ([#526](https://github.com/gerchowl/crank/issues/526))
- Link keeper (ADR-0002 §5.1, no UI yet): `Core::links_intent` warms the paired trainer and strap up in parallel while a
  ride is likely and lets them go after 5 min idle, 60 s in the background or at once on hide, sleep, Devices or
  "Release trainer" (which latches the trainer); nothing is written while warm. `ride_load` takes warm links with no
  Bluetooth work and awaits running attempts; a loaded ride that is not started is discarded after 10 min without
  input or on sleep, and "Release trainer" on it unloads it (refused during a started ride); a `not_found` device is
  retried on its advertisement in a capped scan (30 s continuous, then 4 s every 30 s); quitting releases the keeper's
  links within the cap; the simulator gets a "not advertising" latency
  ([#469](https://github.com/gerchowl/crank/issues/469))
- Settings and Devices in direction A (DESIGN §5.9): the section list and one panel on the 12-column grid, 32 px controls;
  Devices as two tables (Paired, Nearby) with a hint before the first scan, and Forget asks first, in place of the row
  (Cancel focused, Esc cancels). Pair buttons' names start with their visible words (WCAG 2.5.3). Three new design
  fixtures (`devices-found`, `devices-pairing`, `devices-forget-confirm`) and a whole-screen no-clip check for Settings
  and Devices ([#527](https://github.com/gerchowl/crank/issues/527))
- Workouts in direction A (DESIGN §5.7): the library (7 columns) and the picked workout's panel (5) on the 12-column grid;
  the library is a listbox (↑ / ↓ / Home / End pick, one tab stop) whose rows wrap a long name; the panel shows the
  profile, Ride this (32 px, "Loading ride…" while its load is in flight), the compiled summary with time-in-zone bars, and every
  block. Six new design fixtures (`workouts-empty`, `workouts-list-error`, `workouts-blocked`, `workouts-loading`,
  `workouts-load-error`, `workouts-long`) and a whole-screen no-clip check for Workouts
  ([#528](https://github.com/gerchowl/crank/issues/528))
- Review and History in direction A (DESIGN §5.5, §5.6): Review shows the ride just ridden's power, heart-rate
  (80–200 bpm) and cadence traces on one time axis beside its figures, then planned against ridden; History is a table
  of rides, newest first, each with a 32 px Review button, marking the ride last opened. Eight new design fixtures
  (`review-*`, `history-*`) ([#529](https://github.com/gerchowl/crank/issues/529))
- Today in direction A (DESIGN §5.1): the placeholder becomes four panels on the 12-column grid. Today's ride shows
  the load started in Workouts, with Start ⏎ once it is loaded, or "Nothing planned" with Pick a workout. Devices shows
  who is paired and the loaded ride's links, and leads to pairing when no trainer is paired. Last 7 days shows the
  minutes ridden each local day (TSS once the summary has it, [#570](https://github.com/gerchowl/crank/issues/570)),
  and Last ride the newest ride with Review. The ride-load notice leads the main region, styled with tokens and 32 px
  buttons. Eight new design fixtures (`today-*`, `settings-ride-loaded`)
  ([#530](https://github.com/gerchowl/crank/issues/530))
- Link contract (ADR-0002 §5.1.4, no UI yet): the `links_intent` command answers `null` once the intent is applied, its
  effect arriving as the link channel's next frame (#588 step 2, [#597](https://github.com/gerchowl/crank/issues/597));
  `links_open` opens the window's `Channel<LinkFrame>` (each frame the complete state: every paired device's phase and
  a warm device's latest sample), acked by `links_ack` with one frame in flight, changes coalesced into the next frame
  and at most 10 Hz (`LinkFrame.seq`, +1 per change of the keeper's state, is what `links_ack` names); `device_links`
  reports the keeper's `phase` ([#470](https://github.com/gerchowl/crank/issues/470))

### Changed

- Errors read in the rider's words (DESIGN §5.10, P6): one table in `app/src/errors.ts` maps a refused command's
  `ErrorCode`, and what the rider was doing (read, save, load, ride, live), to what happened and what to do. Today,
  Workouts, the ride-load notice, the Ready sheet and ride refusal row, the live-data notice, History, Settings →
  Athlete model and Settings → Devices no longer show the core's message ("database is locked", "disk I/O error",
  "cannot open the record"); `invalid_input` keeps the core's reason. The ride band says "Ride not responding" instead
  of "Engine not answering", and a stored workout that does not compile says it does not open in this version and to
  delete it instead of its compile chain. The desktop now logs every refused command (`command refused`, with
  `api_command`, `code` and the message; the bug report keeps the first two) and the library logs a stored workout
  that does not compile ([#829](https://github.com/gerchowl/crank/issues/829), [#797](https://github.com/gerchowl/crank/issues/797))

- The library's block list rounds a steady block to whole watts as it does a ramp ("238 W", formerly "237.5 W"; DESIGN
  §5.7), and a block whose ends round to the same watt is steady ("237 W", never "237 → 237 W")
  ([#793](https://github.com/gerchowl/crank/issues/793))
- `WorkoutSummary` (`workouts_list`) gains `error`, and its `totalS` and `tss` are `null` for a stored workout that does
  not compile ([#793](https://github.com/gerchowl/crank/issues/793))
- Normalized power is computed run by run (ADR-0009 §2.3.1.1): the stored ride summary, the engine's live lap
  statistics and `interval_stats` no longer join power across a gap or a pause, and a lap or ride without a 30 s run
  of power has no NP. The stored summary takes its values from the analysis, so a ride with power on under half its
  riding seconds or under 60 s has no average power or NP, and paused seconds count in its duration only. Such a
  summary is stored with `v: 2`; a `v: 1` summary (joined NP) decodes to the same shape. Review shows why such a
  figure is missing under its dash ("power for 0:27 of 0:27", ADR-0009 decision 19), and a version-2 summary stores
  that reason
  ([#718](https://github.com/gerchowl/crank/issues/718))
- Live compliance: a second without an ERG target (a free or SIM block, a ride without blocks) no longer counts as
  excluded; `StreamCompliance.excludedS` now counts only classes 4–9 of ADR-0009 §2.3.2, as the ADR defines it. The
  counted and within seconds are unchanged ([#717](https://github.com/gerchowl/crank/issues/717))
- The workout editor's text box is a CodeMirror 6 view (ADR-0011 §2.1, §2.2, §2.7), with today's behaviour: the
  editor's one history (Cmd/Ctrl+Z, and Edit ▸ Undo / Redo through `beforeinput`), the model's draft as the truth (its
  changes shown as one replacement that keeps the cursor outside it, never read back), nothing sent mid-composition,
  read-only under the AI rewrite's lock, Tab still moving focus on. `@codemirror/view` 6.44.2 and `@codemirror/state`
  6.7.6 (MIT) add 206.6 kB minified / 67.7 kB gzip to the app bundle
  ([#759](https://github.com/gerchowl/crank/issues/759))
- The app reads its live state from the snapshot channel only (ADR-0001 §4.3, step 3b of #598): each window opens
  one channel when the core is up, applies every frame by the one client rule and acks it; the ride, its devices
  (the strap row of the Ready sheet follows `devices.strap`), how it ended, the load in flight and the traces
  (built from the channel's series, so a reload mid-ride backfills them and shows a forced end) come from the
  frames, no more from the ride stream, `device_links` or `ride_status` polling. A 2 s watchdog marks the state
  stale and opens a new channel, which recovers a lost frame; the stale state shows on every route (a notice above the
  page, and the ride screen's "Engine not answering" banner), a broken series update from the core is logged, shown
  the same way and not acked, so the watchdog's reopen 2 s later repairs it by a backfill (a fault on every backfill
  costs one reopen per 2 s), and a refused `ui_open` is said on every route. While a load has not installed its ride
  the ride screen draws the Ready sheet's loading state from the frame, as before.
  `ride_load` answers the ride id, `ride_end` and `device_pair` answer nothing
  ([#598](https://github.com/gerchowl/crank/issues/598))
- Rail item height (DESIGN §18.4): the labelled rail item has its own token, `--control-h-rail` (55 px, derived from its
  border, inset, icon, gap and word), instead of breaking the 40 px rule; the layout audit holds it to that token, and
  every railed design fixture drops its rail-only `button.height` and `button.inconsistentHeight` counts
  ([#555](https://github.com/gerchowl/crank/issues/555))
- `ride_status`: `loading: bool` becomes `load: LoadProgress | null`, the trainer's and the strap's phase while a load
  is under way (ADR-0002 §5.1.4) ([#470](https://github.com/gerchowl/crank/issues/470))
- CI and releases (ADR-0001 §9.6): the required PR gate is Linux only; macOS runs on `release/*` branches, after
  every merge into `dev` and on request. Release candidates `X.Y.Z-rc.N` (bundle version `X·1000000 + Y·10000 + Z·100 + N`, final
  `… + 99`) are cut into `dev` and published as GitHub pre-releases with the zip, its `.sha256` and a build-provenance
  attestation (`.sigstore.json`); final releases wait for Developer ID signing (#426)
  ([#485](https://github.com/gerchowl/crank/issues/485))
- Rail: 76 px wide with 12 px words (`--text-xs`) and `--space-1` side padding, so "Workouts" at 600 weight keeps 5.6 px inside its button (it spilled 2.75 px); content is 908 px at 1024 and 1300 px at 1440. The design suite asserts ≥ 4 px per rail word; DESIGN §6.1, §16.2, §16.3, §17.6 and §18.2 follow (#506, #467)

### Deprecated

### Removed

### Fixed

- The ride screen's "ERG released — spin up to N rpm" banner names the loaded ride's own re-engage cadence, from the
  tuning frozen at its load, not the default 45 rpm: `RidePlan` (the `ride_plan` answer) carries `tuning`, the
  defaults then the stored setting `"tuning"` that the engine runs with (ADR-0001 §7.2). Until the plan has arrived
  the line says "spin up" with no number ([#611](https://github.com/gerchowl/crank/issues/611))
- Each connect of the trainer and the heart-rate strap, reconnect attempts included, looks the peripheral up again and
  retrieves it by its identifier, so no connect goes through a btleplug handle held from before a drop: on macOS such
  a handle connects and takes writes, but its notifications died with the link (btleplug#413). Nothing is cleared, so
  the other device's link stays up. The HIL tool uses the same retrieve (ADR-0002 §6)
  ([#817](https://github.com/gerchowl/crank/issues/817))
- A scan that sees the trainer or the strap during a reconnect gap no longer strands the reconnect. After a drop
  the driver disconnects its old handle; btleplug answers that at once and then, from the app's task, unlists the
  device, also when a scan has rediscovered it in between. btleplug keeps that new handle and its sightings, so
  every later connect failed `NotFound` until a power cycle. A scan's sighting of a device btleplug does not list
  now retrieves it by its id, which lists it again. Model tests of btleplug 0.13.5's three peripheral records
  drive this interleaving for the trainer and the strap, and the rediscovery, the keeper's scan after a ride end, a
  radio power-off and an empty retrieve, through the production connect path
  ([#832](https://github.com/gerchowl/crank/issues/832))
- A successful trainer or strap reconnect is logged at INFO (`trainer reconnected` / `heart-rate strap reconnected`,
  with `attempt` and `gap_ms`), so a link loss and its recovery can be read from the logs (ADR-0002 §6.1.5)
  ([#799](https://github.com/gerchowl/crank/issues/799))
- A page 71 that reaches the FE-C connect after its observe step but before `Link(Ready)` is ignored, like any later
  copy of the step's reply: it describes the trainer before this connect and is reported only through `ConnectEcho`,
  never as an `Observed` of the new link (ADR-0002 §6.1.1) ([#811](https://github.com/gerchowl/crank/issues/811))
- `hil_fec decide11d` refuses a check 11d capture that stops before 40 s after a gap that reconnected (cut short)
  instead of counting the missing gaps as not run. Check 11d switches Bluetooth without blocking the harness's runtime,
  and a signal during a switch waits for it to end before switching the radio back on, so a run never leaves Bluetooth
  off ([#814](https://github.com/gerchowl/crank/issues/814))
- `hil_fec check11d` (and check 11b) no longer abort with "no page 25 for 2 s" right after a reconnect on macOS:
  btleplug keeps the trainer's peripheral handle across a drop, and a link through it takes writes but delivers no
  notification (deviceplug/btleplug#413). The harness reconnect now forgets that handle and retrieves a new one first.
  The product's reconnect has the same exposure, tracked in [#817](https://github.com/gerchowl/crank/issues/817)
  ([#816](https://github.com/gerchowl/crank/issues/816))
- Workouts compile with the rider's HR max, resting HR and weight from the athlete model, not hidden reference values
  (HR max 190, resting 50, 72 kg). HR max is the measured value, else the age (Tanaka) prior, else a named fallback of
  190 bpm; resting HR is the measured value, else a fallback of 60 bpm (ADR-0009 §2.1.2, §2.1.4, amended 2026-12-14).
  A workout with an HR target or an `hr<` end then warns which values it assumed ("HR plan assumes HR max 180
  (estimated) / resting 60 (default)", the new `ValidationKind::HrReferencesAssumed`). An `hr<` target outside resting
  HR to HR max is an error only against a measured bound, and a warning otherwise. `Athlete.weight_kg` is now optional
  ([#751](https://github.com/gerchowl/crank/issues/751))
- A saved workout that uses a variable no longer breaks the library after the rider's FTP falls: the ≤ 400 % FTP
  plausibility check is the parser's input check, as for a literal, never a refusal to compile a stored workout
  (ADR-0008 §2.8), so `$p = 700w` saved at 250 W lists and opens at 170 W as `700w` does, and `ride_load` refuses
  both on the trainer limit ("Target 700 W exceeds max 680 W"). A stored workout that genuinely does not compile is a
  library row of its own ("Doesn't open", the reason in its panel, Delete still offered) and never fails the whole list
  ([#793](https://github.com/gerchowl/crank/issues/793))
- Loading a ride while "Release trainer" discards the loaded one no longer fails with "driver already connected"
  and leaves the trainer `not_found`: a ride's hold on the keeper is given back only once its devices are handed back
  (ADR-0002 §5.1.1), on every way a ride ends ([#573](https://github.com/gerchowl/crank/issues/573))
- `nix build .#crank-app` (and `.#crank-desktop`) from a git checkout builds again: the version string is one
  compile-time constant (`build.rs` resolves the rev, `concat!` joins it), so the binary carries the whole
  `<version> · <rev>` that the flake checks for; the check names the string it missed, and a `build-stamped` flake
  check builds the stamped path with a fixed rev on every CI run
  ([#659](https://github.com/gerchowl/crank/issues/659))
- Ride screen: the workout strip's blocks no longer run past the strip into the key row in the app. WKWebView resolved
  the bar's `height: 100%` (a replaced element in a `minmax(0, 1fr)` grid row) against the whole strip; the bar is now
  a cell the grid sizes, which the SVG fills absolutely. The design audit gains generic invariants on every fixture and
  size (`layout.contained`, `layout.landmarks`, `layout.textOverflow`, with declared exemptions), and `just
  design-webkit` runs them in the system WKWebView, where this one showed
  ([#630](https://github.com/gerchowl/crank/issues/630))
- A route imported from a file written with `-0` (an elevation, or `lon="-0.000000"` just west of Greenwich) no
  longer holds −0.0, which JavaScript's JSON turns into 0: the importers write +0.0 and `Route::check` refuses −0.0
  (ADR-0005 §2.1 "One zero", [#578](https://github.com/gerchowl/crank/issues/578))
- Ride screen metric column on one grid (DESIGN §18.3 "Metric grid"): the same label-to-value gap and slot-to-slot gap
  in every slot, T2 values right-aligned so W, bpm and rpm share one column, and the target written "250 W" like the
  plan; the block strip's labels sit `--space-1` under the bar, flush left with their block, and shed the name, then
  the watts, then to a leader on a block too short for them. The layout audit checks both (`metrics.*`,
  `strip.label`), with a 30 s-block fixture, and the §18.2 minimum is re-counted to 453 px with the column's borders
  (465 px once #97 brings the power band back) ([#581](https://github.com/gerchowl/crank/issues/581))
- The workout DSL printer escapes a newline inside a label (`\` then the newline), so every label it prints reads
  back as the same label ([#539](https://github.com/gerchowl/crank/issues/539))
- serde_json parses floats exactly (`float_roundtrip`, workspace-wide), so a value read back from JSON has the bits
  it was written with; its default parsing can be one ULP off ([#539](https://github.com/gerchowl/crank/issues/539))
- `hil_fec analyse` (Part B) reads a capture once into one timeline (ADR-0007): stamps must not go back in file
  order and no line may be malformed (else no result), ties count in file order, and checks read typed events only
  (samples, writes, requests, command statuses, measurements, stamps); checks 5, 7 and 9 read power and cadence
  from updates (the page-25 count changed), the others every page 25 as before; checks 6, 9 and 12 must write exactly their procedure's control writes, and a check 6
  that does not measures no power lag; check 8 needs 3 fresh speeds per segment; the live silence guard and the
  analyser share one threshold; the reply accounting no longer panics on a missing line. The live writer stamps
  each line under the capture lock (`Capture::record_now`, `record_aux_now`), so file order is time order
  ([#516](https://github.com/gerchowl/crank/issues/516))
- `hil_fec check12` follows ADR-0007 §2: after `Free` it cues the rider to stay in this gear, holds 90 rpm 15 s,
  stamps the 70 rpm cue, holds 70 rpm 15 s and asks whether 70 rpm got clearly easier (`y` / `n` / `s` after a
  shift). `analyse` reads release from the ratio of the median power of the updates at 65–75 rpm to that at
  85–95 rpm and the answer: PASS iff r ≤ 0.85 and `y`, FAIL iff r ≥ 0.95 and `n`, otherwise no result; ERG must have
  held 180–220 W before `Free`, each window needs 15 updates, and a window below the 8 W power floor (slower than a
  10 km/h road) is no result. The sim gets a speed per rpm (gear), a shift at a
  cue and a non-releasing trainer ([#616](https://github.com/gerchowl/crank/issues/616))

### Security

## [0.1.0](https://github.com/gerchowl/crank/releases/tag/0.1.0) - 2026-11-03

### Added

- stylelint (17) in `pnpm -C app lint`: token-only colours and sizes, no unknown `var(--…)`, no `outline: none`
  (DESIGN §18.7 rules 1 to 3, [#454](https://github.com/gerchowl/crank/issues/454)); the shell and ride stylesheets
  now use the theme tokens, so a few sizes moved to the nearest token
- Release workflow adopted from devkit: `prepare-release`, `release` and `abandon-release`
  ([#428](https://github.com/gerchowl/crank/issues/428))
- Direction A design tokens in `theme.css` (space, radius, type, control height, graphite palette in both themes)
  and locally bundled Inter and JetBrains Mono ([#453](https://github.com/gerchowl/crank/issues/453))
- `ride` and `device` spans in `traces.jsonl`, ended before vigil shuts down; the `coach` span follows with the first coach call
  ([#465](https://github.com/gerchowl/crank/issues/465), [#474](https://github.com/gerchowl/crank/issues/474))

### Changed

- Desktop logs go through vigil: OTLP/JSON Lines `logs.jsonl` and `traces.jsonl` in the log directory, `CRANK_LOG` filter,
  7-day retention and size caps; a `CRANK_CAPTURE_DIR` capture keeps everything. The old `crank.log` is left in place
  ([#414](https://github.com/gerchowl/crank/issues/414))
- Loading a ride connects the trainer and the strap at the same time, so a cold load takes the longer of the two
  connects (at most 15 s) instead of their sum, and each connect phase is logged with its duration
  ([#468](https://github.com/gerchowl/crank/issues/468))

### Fixed

- Devices: a nearby device that is already paired shows "Paired as trainer/strap" with Forget instead of "Pair as"
  for that role ([#436](https://github.com/gerchowl/crank/issues/436))

