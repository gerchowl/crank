# ADR-0010: Workout language: keep the declarative DSL (no script layer); ranged repeats that end on a ride-time condition

- **Status:** Accepted (owner, 2026-11-27: items 1–12 approved as written; item 13, the cadence trigger, declined for v1); domain part implemented (#746: grammar, tree, compile at the maximum, ranges, validations; #747: the `workout::until` evaluator), engine, app and analysis not yet (#748–#750)
- **Date:** 2026-11-27
- **Issue:** #736
- **Related:** `docs/DSL.md` (grammar), ADR-0008 (variables, pinned ramps; accepted, not implemented), ADR-0009 (analysis,
  planned vs ridden), ADR-0002 §7 (ERG policy), DESIGN §17 (live workout edits, the plan overlay; #240), #224 (engine end
  rules for open-ended blocks), #653/#731 (outline edits), #699 (generation), #732 (lint, completion), #627 (ERG
  reachability warning), #257 (FIT export)

## For the owner

Each line needs a yes or a no; the section in brackets has the reasons and the rejected alternatives.

1. **Keep the declarative DSL** as the one workout language: stored, edited, rewritten, compiled and ridden. **No
   script layer (Starlark or another)** now, neither as a replacement nor as an optional generator in front of it
   (§2.1). The conditions you asked for act during the ride, and a script that runs before the ride cannot express them.
   They belong in the declarative tree in every option (§1.2).
2. **ADR-0008 stays as accepted**, unchanged, and is implemented first. Its `Num` (literal or `$variable`) also
   covers the new fields below, with ADR-0008's spacing rule: `x` glued after a number, spaced after a variable
   (`3..10x`, `$lo..10x`, `$lo..$hi x[hr>=$hrv](…)`). **A pin may not reach across a ranged set's end**, because the
   block on the other side depends on how many reps are ridden. It is a compile error that says what to write instead.
   The cost: a cool-down written `ramp auto-40%` right after a ranged set needs its start power written out
   (`ramp 120%-40%`). Nothing is re-pinned during the ride (§2.2).
3. **Ranged repeat:** `3..10x[hr>=170](30s 120%, 15s 50%)` means at least 3 and at most 10 reps, ending after the rep in
   which HR reaches 170 bpm. Your example reads:
   `3x("Pump" 3..10x[hr>=170, !last](30s 120%, 15s 50%), "Long rest" 4m 40%)` (§2.3).
4. **Bounds are mandatory**: a rep range needs a condition, a condition needs a rep range, and `min < max`. Every
   workout keeps a finite, known length range. That one is 18:00 to 33:45 (§2.3, §2.6).
5. **Trigger in v1:** heart rate rising to a value, `hr>=N` in bpm. It must hold for **5 consecutive valid seconds**.
   There is no `hr<N` set trigger: recovery downwards is already today's `hr<` step. Cadence, power and time-in-zone
   triggers are not in v1 (§2.4). Say yes to item 13 if you want cadence too.
6. **When a set ends:** the trigger is watched **only in the work blocks (≥ 80 % FTP) of reps `min` and later**, as FIT
   counts only active steps. HR still high from the previous set or from a rest therefore cannot end a set early. Once
   the trigger has held, the set ends at the end of that rep. With `!last`, the short rest of the final rep is dropped
   and the ride goes straight to the block that follows (§2.5).
7. **HR lost** (strap gone, or no valid HR for 10 s at a rep's end): the set ends after rep `min`, or after the current
   rep if `min` has passed. A visible note says so. A lost signal always resolves to the bound with **less work**
   (§2.5). For a ranged repeat that is `min`. For today's `hr<` recovery step it is the longer rest (ADR-0001 §5),
   already decided.
8. **Compile at the maximum:** the compiler expands every ranged repeat to its `max` reps, so every gate (errors, the
   health cap, W′bal, ERG reachability #627, expansion limits) runs on the worst case. During the ride an early end
   **suppresses** the remaining reps through DESIGN §17's overlay (a new kind, `until_met`, actor `plan`). The ERG
   control law does not change (§2.6, §2.7).
9. **Ranges, not guesses**, before the ride: the Ready sheet and the library show the length and TSS as ranges
   (for example "18:00–33:45 · TSS 41–63"). Their ends come from compiling at all-`min` and at all-`max` (§2.8).
10. **Rider and coach:** End set, Skip and suppress work on a ranged set as on any repeat. `repeat_once` is refused on
    it (`ranged_repeat`), because the condition owns its count. The coach's ±% applies to targets as today. The coach
    never changes a range (§2.9).
11. **Analysis records each set's outcome**: reps ridden, why the set ended (`condition_met` with time and value,
    `max_reached`, `signal_lost`, `rider_end_set`) and the trigger value. Reps you didn't need are not counted as
    skipped or missed. "Reps to reach the trigger" becomes a set statistic, shown with no verdict (§2.10).
12. **Effect on #732 and #699:** #732 gains vocabulary (`..x`, `hr>=` in repeat options) and the new errors, not a
    second tool. #699's generator may write ranged sets in its template families, through the same parser and gates.
    Neither changes design (§2.11).
13. *(Optional, recommended no for v1)* a cadence trigger `cad<N` ("until I can't hold 80 rpm"), held 10 s and watched
    only in work blocks after ERG settles (§2.4).

## 1. Context

The owner asked (2026-11-27, #736):

> should the workout 'text' become a starlark or sth? the reduced but complete coding? before we do some hand-rolled
> new language stuff? in the end it needs to spit out a correct 'workout' by our gates. To also allow fancier workout
> structures, e.g. intervals of fixed time with short rests that pump the HR up, and then either on total reps or e.g.
> a HR threshold go into a longer rest block before repeating.

### 1.1 What exists (dev at `0438c9b1`)

- **The DSL is declarative and small.** `parse_dsl` / `print_dsl` (`crates/crank-domain/src/workout/dsl.rs`) round-trip:
  `parse(print(t)) == t` (ids aside), printing idempotent, property-tested (DSL.md). The grammar has steps with an end
  (time, kJ, `lap`, `hr<N min..max`), a target and cadence, plus repeats with progression and `!last`. Errors are typed
  (`DslErrorKind`) with UTF-16 spans. The parser bounds nesting at 32 levels.
- **The tree is the stored form, the text is derived** (ADR-0008 §1). `Workout { id, name, ftp, nodes }` is what the
  library holds and what a ride snapshots. Every outline edit (#653, #731) changes the tree and commits it with its
  canonical text.
- **The compiler flattens before it times.** `compile_workout` (`compile.rs`) expands repeats into `FlatBlock`s
  (`compiled.rs`). Each block has `path`, `iteration`, `start_s`, `dur_s`, `power_from/to`, `phase` and `dur_range_s`
  for open-ended blocks. The compiler also produces `total_s`, `total_range_s`, TSS, IF, time in zone and typed
  `ValidationIssue`s. Hard limits are `CompileError::ExpansionLimit` (100 000 node visits) and `TraceLimit` (604 800
  s). These are the "gates".
- **The engine runs compiled blocks only.** Today it advances when `block_elapsed >= block_ticks(dur_s)`
  (`crates/crank-engine/src/engine.rs`, the block sequencer). **The `hr<` end is not evaluated during the ride yet:** a
  recovery block lasts its compiled estimate. That is #224 (open): "end rules for open-ended blocks (hr_recovery maxS,
  kj) in block sequencing". ADR-0001 §5 already fixes the loss rule: "`hr_recovery` blocks fall back to their `maxS`
  with a visible notice".
- **Live edits** (DESIGN §17, #240, designed, not implemented) keep `CompiledWorkout.blocks` immutable for the ride.
  Edits live in an overlay (`suppressed`, `extend_s`, `added`). `effective()` and `block_status()` are pure
  functions in `crank-domain`, and the `ride_edit` log rebuilds the overlay (§17.4). Its invariant: the ridden
  sequence minus added reps is a subsequence of the compiled one.
- **ADR-0008** adds `$variables` (arithmetic only in declarations) and pinned `auto` ramps, with names kept in the tree
  (`Num = Lit | Var`). It is accepted and not implemented.
- **#699** (generation): the generator is "rules + settings" producing "a template family written in the DSL (ADR-0008
  variables and pinned ramps make templates a few `$` values)". Providers decide settings, "never trusted unvalidated".
- **#732** (design in progress): lint, completion and "did you mean" come from the Rust parser and compiler, with no
  grammar duplicated in TS.

### 1.2 The two questions are not the same question

The owner's second wish ("either on total reps or a HR threshold") is a decision **during the ride**: how many reps
happen depends on the rider's heart rate that day. A script that runs **before** the ride (Starlark or any
other) sees no heart rate and can only emit a fixed tree. Giving it live HR would put the script in the ride loop, which
every option forbids (§2.1). So the conditional structure must be a declarative node that the compiler bounds and the
engine evaluates, **whatever language writes the tree**. Question 1 is therefore only about authoring and generation,
and it has to be judged on what a script would add there.

### 1.3 How other tools do conditional workouts

| Tool | Conditional end | Bounds | Source |
|---|---|---|---|
| Garmin devices (Edge) | **Repeat Until**: "repeat a 5-mile step for 60 minutes or until your heart rate reaches 160 bpm", set with "Back to Step" | one condition per repeat | Garmin Edge manual, "Repeating Workout Steps" |
| FIT workout file (Garmin FIT SDK) | `repeat_until_hr_greater_than` / `repeat_until_hr_less_than` (field `repeat_hr`), also `repeat_until_steps_cmplt`, time, distance, calories, power. "Only the workout steps with an Intensity type Active are part of the criteria to stop or continue" | one condition per repeat step, no min/max pair | FIT SDK, Workout file type |
| intervals.icu | no HR-conditional step. "Press lap" ends a step on the lap button (Garmin only). The developer put "end step when HR reached" on a to-do list. Not observed as shipped | n/a | intervals.icu forum, "Workout Builder: Duration types" |
| Zwift `.zwo` | `IntervalsT` has `Repeat`, `OnDuration`, `OffDuration`, `OnPower`, `OffPower`: a fixed count. No conditional element observed in the community reference | n/a | h4l zwift-workout-file-reference |
| TrainerRoad | workouts are fixed. Adaptive Training changes **which** workout comes next, not the structure of a workout in progress | n/a | TrainerRoad support, Adaptive Training Overview |
| crank today | `hr<118 2m..4m 40%`: a step-level condition **with both bounds** | min and max duration | DSL.md |

What we borrow: Garmin and FIT have "repeat until HR" at the **repeat** level, and FIT counts the condition only on active
steps. What we add is crank's own rule from `hr<`: **both bounds always written** (FIT has only the condition, and a
lost strap leaves the device to decide). No surveyed tool used a scripting language for workouts. All of them
(`.zwo` XML, FIT, intervals.icu text, ERG/MRC) are declarative data.

## 2. Decision

### 2.1 Language strategy: (A) keep and extend the declarative DSL

Compared on every axis the brief names (evidence in the cells, crate facts checked 2026-11-27):

| Axis | (A) DSL + ADR-0008 | (B) DSL + optional pre-ride script that emits a tree | (C) script replaces the DSL |
|---|---|---|---|
| Round trip with the outline and canonical text | Holds: tree ⇄ `print_dsl`, property-tested. ADR-0008 keeps names in the tree | Holds for the **emitted** tree only. An outline edit of a generated workout cannot flow back into the script (a program is not a function of its output), so the workout **detaches** from its script on the first edit, or the edit is lost on the next run | Breaks: the outline would have to edit code. Printing a tree back into an equivalent program with its loops is not defined, so the outline's one-undo-step edits (#731) have no target |
| Coach and rider adjustments (DESIGN §7.1, §17) | Unchanged: they act on `FlatBlock`s | Unchanged (same tree) | Unchanged only if the script still emits a tree, which makes it (B) without a stored DSL |
| AI rewrites (#699, ADR-0008 §2.12) | The model writes short grammar-constrained text. The content hash covers the selected node. The parser refuses anything else | Model-written **code** would be executed, which is a new attack surface. starlark-rust says it "should in general not be considered secure against truly malicious code" (`set_max_heap_size` doc) | Same as (B), for every workout |
| Analysis (ADR-0009: a known plan) | `compiled_json` is the plan | Same once emitted. The script and its inputs are provenance only | The plan exists only after evaluation, so a stored workout is not a plan until it runs |
| Safety: nothing in the ride loop, termination | Parse and compile are bounded (`NestingTooDeep`, `ExpansionLimit`, `TraceLimit`) | Runs before the ride only. Termination by `Evaluator::set_max_tick_count` (deterministic, counted per loop back edge). The heap limit is "best-effort and should absolutely not be treated as a way to guarantee bounded memory use" (starlark-rust docs). Then the same gates | Same as (B), on every load |
| Errors and #732 tooling | One grammar: typed kinds, UTF-16 spans. #732 builds lint and completion on it | Two languages and two toolchains: starlark's own LSP and linter (`starlark_lsp`) beside #732's, both inside the WKWebView editor | One toolchain, but #732's design (keywords, units, `$vars`, "did you mean") is redone for a general language |
| Storage and migration | ADR-0008's `vars` (default empty), new optional fields below. Old JSON loads unchanged | A new provenance field (script text, args, host-API version). Old data unchanged | Every stored workout and ride snapshot migrates. The frozen-TS parity vectors (`tests/vectors/*.json`) no longer apply |
| Cost | ADR-0008 (designed) plus §2.3 | `starlark` 0.14.3 (2026-11-21, Apache-2.0, on the deny allow-list): 37 non-optional dependencies (among them `rustyline`, `debugserver-types`, `dashmap`, `regex`, `blake3`, `bumpalo`), a 695 KB crate. Its README says it does "_not_ aim for API stability between releases" or "for minimal dependencies". It cannot go into `crank-domain` (pure, three dependencies, ADR-0001 §2), so it needs a new crate, a `deps-edges` change and a host API (the `step()`/`repeat()` builtins) to design, version and test | (B)'s cost plus the migration |

**What a script would add**, stated fairly: loops and arithmetic at generation time, such as a pyramid of `n` steps, a
ladder built from a list, or `if ftp < 200`. Each of these is either:

- **writable in the DSL already:** a pyramid is a handful of lines, and ADR-0008's variables let it be retuned from one
  line; or
- **generator logic, which #699 places in Rust:** the built-in rules are tested Rust that build `Vec<WorkoutNode>`
  directly and pass the same gates. A provider (local model, user endpoint) returns **settings** validated against a
  schema, never code.

**The strongest case for (B)** is a one-shot **template wizard**: a script runs once, emits DSL, and the result is
stored as an ordinary workout, detached from the script by design. That removes the round-trip objection, because
nothing is ever written back. What is left is still against it:

- The same wizard needs no language. A form in the app (sets, reps, target, rest) or one of #699's Rust template
  families, filled from settings, emits the same tree through the same gates, and it is tested like the rest of the
  domain.
- If users write the wizard scripts, the cost row stands: a second language and toolchain, 37 dependencies and a host
  API to version. If an AI writes them, generated code gets executed, which is the attack surface #699 avoids by
  returning settings only.
- A detached output is only as good as the DSL it emits, so every structure the wizard can produce must exist in the
  DSL anyway (§2.3 included).

So (B)'s distinct value is **user-written generator programs**. Nobody has asked for that, and it costs a second
language, a dependency tree larger than the rest of the domain crate, and a one-way trip out of the editor.

- **Decision:** (A). Starlark (B) and replacement (C) are **rejected** for now. The reasons are in the table, and
  §1.2 shows the owner's conditional structure needs (A)'s declarative node under every option.
- **What would reopen it** (a new ADR, not a deferral): a real need for user-authored generators that #699's settings and
  template families cannot meet, shown with examples. Rhai (`rhai` 1.27.0, MIT OR Apache-2.0, operation limits) would
  then be evaluated against Starlark. Both would emit trees through the gates of §2.6 and never run during a ride.

### 2.2 ADR-0008 under this decision

**Kept as accepted, implemented first, unchanged.** ADR-0008 §2.13 ("a pin is not re-worked out during the ride",
except `repeat_once`) stays exactly as written. Two links to this ADR:

- **Variables in a range.** The new numeric fields (`min` reps, the trigger's bpm) are `Num`. A range written with
  variables uses ADR-0008's spaced count form, because `VAR` takes every letter and digit after `$` (ADR-0008 §2.6),
  so `$hix` would be the name `hix` (ADR-0008 §2.9: "`$sets x(…)` with a space before `x`"). The forms are
  `3..10x[…]`, `$lo..10x[…]`, `3..$hi x[…]` and `$lo..$hi x[…]`, with `[hr>=$hrv]` for the trigger. This is ADR-0008's
  rule (§2.9 grammar: `COUNT "x"` is one word, `VAR " " "x"` two) applied to the range's upper end: **glued after a
  number, spaced after a variable**. `$lo..10 x` is refused as `3 x(…)` is today, and canonical printing follows the
  same rule. The range itself is one word, as ADR-0008 already accepts for `hr<118 $z..4m`.
- **No pin across a ranged set's end.** ADR-0008 §2.2 resolves a pin against the compiled timeline, where a ranged
  set has `max` reps. When a set ends early at rep `k`, exactly two seams change neighbours, and a pin on either would
  then name a block that is no longer next to it. Re-pinning during the ride is not an option: ADR-0008 §2.13 rejects
  it (and §2.13.1 makes `repeat_once` the only exception), a pinned block may already have started, and an end by the
  rider (End set, suppressing optional reps) moves the same seams. So both seams are **compile errors** that block Ride
  this, `ValidationKind::PinAcrossRangedRep`, in the spirit of ADR-0008 §2.3 ("no guessing"):
  1. **A pinned start on the block played first after the set** (the block after the repeat, or, when the set ends an
     outer iteration, the next iteration's first block). Compiled, it pins to rep `max`'s last played block. Ridden,
     it follows rep `k`. Golden, FTP 280: `10m 50%, 3..10x[hr>=170, +5w, !last](30s 120%, 15s 50%), 2m ramp auto-40%`
     is refused on the ramp: compiled it would start at rep 10's 381 W (336 + 9 × 5 W), which leaves a 30 W step down
     after an end at rep 4 (351 W). Message: "'ramp auto-40%' starts after a ranged set (3..10 reps), so its start
     would depend on how many reps are ridden. Write its start power (e.g. 'ramp 120%-40%') or pin its end instead."
  2. **A pinned end on the block played last in a rep**: the last child, or with `!last` the second-last child. For a
     non-final rep that end points at the next rep's first block (without `!last`) or at the same rep's last child
     (with `!last`); on the rep where the set ends it would have to point at the block after the set. Either way the
     block has started before the decision is known (§2.5). Goldens: `3..10x[hr>=170](30s 120%, 15s ramp 50%-auto)`
     and `3..10x[hr>=170, !last](30s 120%, 10s ramp 100%-auto, 15s 50%)`, each refused on the ramp with: "'ramp
     100%-auto' can end a rep of a ranged set (3..10 reps), so its end would depend on whether the set goes on. Write
     its end power (e.g. 'ramp 100%-50%') or pin its start instead."

  Unaffected, because their neighbour is the same whatever `k` is: a pinned start on a rep's first child (rep 1 pins
  to the block before the set, later reps to the previous rep, which was played whole), except when the set both
  starts and ends an outer iteration: from the second iteration on, rep 1's first child is then the block played first
  after the previous iteration's set, refused by item 1 (`3x(3..10x[hr>=170, +5w](ramp auto-120%, 15s 50%))` is
  refused); any pin between two children of
  one rep, apart from item 2; a pinned end on the block before the set (rep 1's first block); and, with `!last`, a
  pinned end on the last child (it is played only when another rep follows). With both seams refused, an early end
  only removes blocks, so no target is ever created and the ridden sequence stays a subsequence of the validated one
  (§2.6).

### 2.3 The ranged repeat: syntax and model

```ebnf
repeat    = ( COUNT | RANGE ) "x" [ "[" option { [","] option } "]" ] "(" workout ")" ;
RANGE     = END ".." END ;                     (* min..max reps, 1 ≤ min < max *)
END       = COUNT | VAR ;                      (* "x" glued after a COUNT upper end, spaced after a VAR one, §2.2 *)
option    = SIGNED "w" | SIGNED "%" | "!last"
          | "hr>=" ( INT | VAR ) ;             (* until: HR rises to N bpm; VAR: bpm, one word "hr>=$hrv" *)
```

- `RANGE` and exactly one trigger option go together. A range without a trigger, a trigger without a range, a second
  trigger, and `min >= max` are parse errors with spans (§2.11).
- Same spelling as today's `hr<118 2m..4m` (comparison glued to `hr`, `..` for a bounded range). Every word is a parse
  error in today's grammar (`3..10x` is not a `COUNT "x"`, and `hr>=170` is not an option), so **every text that parses
  today parses to the same tree and prints byte-identically**, which is ADR-0008 §2.15's guarantee kept.
- **Canonical printing:** `3..10x[hr>=170, +5w, !last](…)`: the range in the count position, the trigger first, then
  today's options in today's order.
- **Progression** `[+5w]` applies per rep index exactly as today (rep `k` adds `k`·value), so rep `k` is the same block
  whether or not the set ends early.
- **Nesting:** ranged repeats nest in fixed ones (the owner's `3x(…)`) and in each other. Each **instance** (a group in
  §17.1's `GroupId` sense, one per enclosing iteration) has its own trigger state.

Model (serde, `specta`). Existing JSON loads unchanged:

```rust
pub struct RepeatNode {            // as today; `count` is the maximum
    /* id, label, count, children, progression, skip_last_rest */
    #[serde(default)] pub until: Option<Until>,
}
pub struct Until { pub min: Num, pub trigger: Trigger }   // Num from ADR-0008 (f64 until it lands)
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger { HrAtLeast { bpm: Num } }                 // tagged, so later variants (§2.4) add without migration
```

The owner's example, with `!last` so the final short rest gives way to the long rest:

```text
"Warm-up" 10m ramp 45-70%
"VO2 HR sets" 3x("Pump" 3..10x[hr>=170, !last](30s 120%, 15s 50%), "Long rest" 4m 40%)
"Cool-down" 8m ramp 55-40%
```

One instance is 3 × 45 s − 15 s + 4 min = 6:00 at least, and 10 × 45 s − 15 s + 4 min = 11:15 at most. All three take
18:00 to 33:45.

### 2.4 Triggers

| Trigger | v1 | Reason |
|---|---|---|
| `hr>=N` (bpm) | **yes** | The owner's case. HR is the one signal that is not the controlled quantity in ERG. It matches FIT's `repeat_until_hr_greater_than` |
| `hr<N` as a set trigger | **no** | Watched in work blocks (below), HR below a value means "not yet working hard", which is true from rep 1, so the set would always end at `min`. Recovery downwards is today's `hr<` **step** end, which is the right construct for it |
| `cad<N` (fatigue: "until I can't hold 80 rpm") | owner item 13, recommended **no** for v1 | Meaningful in ERG, where power is held and cadence falls first. But cadence drops at every block change and in ERG's low-cadence release (ADR-0002 §7), so it needs work-block-only evaluation after settle, a 10 s hold, and a design for the release. Worth its own small amendment once HR triggers have been ridden |
| power (`pwr<N`) | **no** | In ERG the trainer holds power, so the condition says nothing about the rider. In resistance or SIM it would be the rider's own failure; revisit with free/SIM sets |
| time in zone ("until 3 min accumulated at ≥ 170 bpm") | **no** for v1 | A useful VO2 prescription, but it is a cumulative accumulator, not a threshold. It fits the same evaluator later (one more `Trigger` variant) without changing §2.5–§2.10 |
| % HR max / % LTHR | **no** (bpm only) | Today's `hr<` is bpm. ADR-0008 variables let a library workout declare `$hrv`. Zone-relative triggers wait for the athlete model's HR references (ADR-0009 Part 1) to be implemented |

**Which seconds are watched.** Only riding seconds inside **work blocks** (phase `work`, ≥ 80 % FTP, the compiler's
classification) of reps `min` and later. Two reasons:

- FIT's rule: "only the workout steps with an Intensity type Active are part of the criteria to stop or continue"
  (§1.3).
- HR lags effort and stays up between sets. In the owner's example, the second instance starts 4 min after a set that
  ended at ≥ 170 bpm, and in a 30/15 HR keeps rising through the short rest. Watched from rep 1, or during rests, a
  set would latch on HR left over from earlier work and end at `min` every time. From rep `min` on, the latch
  reflects the work of the reps that decide.

A rep with no work block cannot be watched. A ranged set whose reps have none is a compile **error**,
`TriggerNotWatched` (§2.6).

**Signal and debounce.** The trigger reads the same 1 Hz HR the record stores (`SecondRow`, ADR-0009 §2.3.1.1: NaN
where no valid sample arrived). A **valid** HR second is a finite bpm above 0 (NaN, infinite, zero or negative is
no reading; confirmed in the #837 review). It **holds** after **5 consecutive riding seconds** with a valid HR meeting the
comparison. A NaN second, a paused second or an **unwatched** second (a rest or other non-work block) resets the
run, so a run never spans two work blocks separated by a rest (adjacent work blocks such as `30s 120%, 30s 110%` keep
the run). The hold means "HR at or above N for 5 s while working". Carrying a run
across a rest would let 3 s at the end of one work block and 2 s at the start of the next latch, which are two
separate touches, the artefact the hold exists to reject. A set whose work blocks are all shorter than the hold
could never latch, so `TriggerNotWatched` also covers it. This rejects a single-sample strap artefact (#258 "HR
garbage") without a smoothing filter whose lag would need its own tuning.

**Hysteresis:** none is needed, because a trigger **latches once per instance**. After it has held, nothing un-holds
it, so there is no chatter at the threshold to suppress. Each new instance (the next outer iteration) starts unlatched.

### 2.5 When a set ends, and HR loss

The decision is made at **rep boundaries**, so a rep is never cut in the middle of its work:

- At the end of rep `k` (1-based; "end" = its last child ends or is skipped), the set **continues** unless one of these
  holds: (a) `k = max`; (b) `k ≥ min` and the trigger has latched (it is watched only from rep `min`'s work blocks,
  §2.4); (c) `k ≥ min` and HR is **lost**.
- **`!last` on a ranged set:** the final rep drops its last child, as today. Because the final rep is only known at run
  time, the decision for rep `k` is taken **when its last child would start**: if the set ends at `k`, that child is
  suppressed and the ride goes straight to the block after the set. If that last child is itself a work block and the
  trigger latches during it, the latch counts at the next decision point, which under `!last` is the start of rep
  `k + 1`'s last child. A rep is never cut.
- **HR lost** means: the engine's HR-loss state (ADR-0001 §5: HR metrics `null`), or no valid HR second in the last
  10 s, at the decision point. HR loss never pauses the ride (ADR-0001 §5), so a set with a lost strap ends after rep
  `max(min, k)`, the bound with less work. The rider sees "HR lost · set ends after this rep" in the target sub-line.
  If HR returns before the decision point, evaluation simply continues; a run in progress was already reset by the NaN
  seconds. The 10 s are the ride's **last 10 riding seconds, wherever the set began** (architect ruling, #837 review):
  seconds before the set count, so a strap already dead before `1..5x[hr>=170](6s 120%)` ends it at rep 1, not
  after 10 s of the set. Paused seconds are not riding seconds and do not count.
- **The reason at a decision point** (stated rule, #837 review): a latched trigger is recorded as `condition_met`
  whenever the set ends with it, also at rep `max`, so §2.10's "reps to trigger" is kept; otherwise `max_reached` at
  `max`, and `signal_lost` for an HR loss from `min` on before `max`.
- **Principle, for every conditional end:** a lost signal resolves to the bound with **less work**. For today's
  `hr<` recovery step that is `max` (a longer rest, ADR-0001 §5, already decided). For a ranged repeat it is `min`.
- **Pause:** workout time and the trigger stop together. Paused seconds are not riding seconds, so they never count
  toward the 5 s hold.
- **The rider always wins:** End set, Skip and suppress (§2.9) act at once, whatever the trigger says.

### 2.6 Compilation and the gates

- **Expand to `max`.** The compiler treats a ranged repeat as `count = max` repeats with a known index, so the
  `FlatBlock` list, `path`/`iteration`, progression and phases are exactly today's rules. A block the ride may drop
  carries an optional field: every block of a rep beyond `min`, and with `!last` also the last child of rep `min`
  (dropped when the set ends there):

  ```rust
  /// Set when the block belongs to a rep the ride may drop: rep `rep` (0-based) of a ranged group with bounds `min..max`.
  #[serde(skip_serializing_if = "Option::is_none")] pub ranged: Option<RangedRep>, // { group_depth, rep, min, max }
  ```

  `CompiledWorkout` gains `ranged_groups: Vec<RangedGroup>` (each instance's `GroupId`, `min`, `max`, trigger, and
  `!last`) and `tss_range: [f64; 2]`.
- **Every gate runs on the maximum**, which is a superset of anything that can be ridden: errors, the health-cap start
  guard (#218), W′bal (`DepletedReserve`/`LowReserve`), the ERG reachability warning (#627), `ExpansionLimit` and
  `TraceLimit`. Because an early end only **removes** whole reps and never creates a target (DESIGN §17.3), the ridden
  sequence is a subsequence of the validated one, which is §17.1's invariant by construction.
- **Validation added:** `TriggerOutsideRange` (the bpm outside the athlete's rest and max HR, the same check as
  `RecoveryTargetOutsideRange`); `PinAcrossRangedRep` (§2.2); `TriggerNotWatched` (no work block in the set's reps, or
  none as long as the 5 s hold, §2.4). All three are errors. A trigger that a fixed-count repeat would make
  pointless (`min >= max`) is a parse error, not a warning.
- **Phases** are classified on the maximum expansion, as `repeat_once` copies phases today (DESIGN §17.1 step 5, #698).
  An early end changes no block's phase.

### 2.7 Execution: engine and overlay

- **A pure evaluator in `crank-domain`** (`workout::until`, no clock, no I/O): a state machine per instance, fed one
  riding second at a time (`hr: f64`, NaN for none). It returns `Latched` / `Running(n)` and, at a decision point, the
  verdict `Continue | End(reason)`. The engine calls it on each closed second (`append_second`, 1 Hz of the 4 Hz tick)
  and at each decision point of §2.5. Replays and the simulator reproduce it exactly.
- **An early end is an overlay edit.** The engine applies `until_met(group, after_rep)`. It suppresses every block of the
  instance's reps after `after_rep`, plus the dropped `!last` child, with a new suppression kind `until_met` beside
  §17.1's `rider` and `set_ended`. It writes one `ride_edit` row (kind `until_met`, **actor `plan`**, input `plan`,
  `param_json` = `{rep, reason, at_s, value}`). The cursor then moves on to the first block after the set, as the
  sequence already says. Consequences:
  - §17's machinery does all the rest: `effective()` drops the blocks, the road greys them, laps close and open as at
    any boundary, crash recovery and #50's resume rebuild the overlay from the log, and Review reads the same fold.
  - No pin is re-worked out: §2.2 refuses every pin whose neighbour an early end could change.
  - `until_met` is not on the undo stack. It is the plan's own decision, like a block ending on time.
  - The `ride_edit` table of §17.4 is not migrated yet (#240 open). Its `kind` and `actor` CHECK lists include
    `until_met` and `plan` from the first migration. If #240's migration lands first, a forward migration adds them.
- **ERG and ADR-0002:** nothing changes in the control law. The transition into the block after the set is an ordinary
  block boundary: the target moves through the eased ERG target (DESIGN §19, #585), compliance and settle restart per
  block (ADR-0002 §7.8), and the soft start is not involved (it belongs to start, resume and reconnect, §7.5). A trainer
  dropout during a ranged set follows ADR-0002 §6 and §7.5 unchanged. The set's trigger watches HR, not the trainer.
- **The evaluator as implemented (#747)**, `crank_domain::workout::until`: `UntilEvaluator::feed(Second)` takes
  `Riding { hr, rep, work }` or `Paused` and returns `Status::Running(n)` / `Status::Latched(Latch)` (the latching
  second's index among the instance's riding seconds and its HR); `decide(rep, engine_lost)` returns
  `Verdict::Continue | End(EndReason)`; `DecisionPoints` gives the block whose entry takes each rep's decision (§2.5),
  as a block index, so a decision is due when the ride crosses it even if skips or suppressions removed blocks in
  between. The rules it applies are §2.4's validity and §2.5's window and reasons. The evaluator stays pure: the
  engine keeps one `HrLoss` over the whole ride (riding seconds since the last valid HR, saturated at 10) and passes
  its copy to `UntilEvaluator::new` at each instance's start; `HrLoss::default()` is the state before the ride's first
  riding second (fewer than 10 riding seconds have passed, so the window cannot show a loss; a strap absent from the
  start is the engine's HR-loss state, ADR-0001 §5). `hr_valid` and `HrLoss` are the helpers #224's `hr<` step end
  shares.
- **Order of work this needs:** #240 (overlay engine step) and #224 (open-ended end rules) come first. The `hr<` step
  end of #224 and this evaluator share the HR-validity and loss rules, so #224 adopts §2.4's validity definition.

### 2.8 Timeline, Ready sheet and estimates

- **Profile and road:** reps up to `min` draw as any block. Reps beyond it draw **hatched / faded** with a bracket
  "up to 7 more · until HR ≥ 170". During the ride, after `until_met`, the dropped reps grey like suppressed blocks
  (DESIGN §17.6). The ride's target sub-line shows "rep 4 · 3–10 · HR 164 → 170", and "HR 170 reached · last rep" once
  latched.
- **Length:** the blocks tile at the maximum, so `total_s` is the maximum (the plan as written). `total_range_s` lower
  bound = the length with every ranged instance at `min`, the upper = `total_s`. No expected value is guessed. A
  "usual reps for this workout" estimate needs ridden history and is ADR-0009's (§2.10), shown only when it exists.
- **TSS range:** `tss_range` is the TSS of the shortest plan (every ranged instance at `min`) and of the longest
  (every one at `max`), each from compiling the workout with those fixed counts (the same compiler, so each is exact
  for its plan), **sorted ascending**, so its first value never exceeds its second. It is **not a bound**. Inserting
  a rep changes the 30 s NP windows across its seams. So the shortest plan can score above the longest, and a count
  in between can land slightly outside the pair, even in a workout with no issue. IF and time in zone show at the
  maximum, labelled "at 10 reps".
  **Amended in the #746 review (PR #821, architect ruling 2026-12-24),** after §4.2's property found counterexamples,
  first in refused workouts and then in ones that ride:
  `30s 200%, 1..2x[hr>=170](6s 80%), 30s 200%` scores 6.0 at 1 rep and 5.7 at 2 (range 5.7–6.0), and
  `30s 100%, 1..3x[hr>=170](6s 80%, 3s 0%), 30s 100%` scores 1.5 at 2 reps against 1.6 at 1 and 3. The text above
  first expected counts in between to fall inside. *Rejected alternative:* the minimum and maximum over every count.
  It is exact for one set, but it costs the product of the ranges across sets, and nested instances vary per
  instance, so it is still not a bound without a cap and a refusal rule.
- **Ready sheet and library:** the length and TSS ranges (for the owner's sets alone, 18:00–33:45). A ranged
  workout without a heart-rate strap paired shows on the Ready sheet: "No HR: ranged sets will ride their minimum
  (3 reps)". This is not a refusal, since §2.5 already defines the ride.

### 2.9 Rider and coach adjustments

- **End set** ends a ranged set at once (reason `rider_end_set`), below `min` too: the rider's choice wins. **Skip**
  moves through blocks as today. A skipped block still completes its rep for counting. **Suppress** of upcoming
  optional reps is allowed (a smaller max).
- **`repeat_once` on a ranged group is refused** with a new code `ranged_repeat`: the condition owns the count, and an
  extra rep beyond `max` would leave the validated maximum (§2.6). Added to DESIGN §17.2's refusal table.
- **Coach:** the ±% and the rider's ± apply to block targets as today (DESIGN §7.1). A coach `replan` may propose
  `end_set` on a ranged set (always an ask, §17.2). The coach never changes `min`, `max` or the trigger.
- **ADR-0008 §2.13** order is unchanged: variables → pins → compile → ride-time adjustments. A trigger value
  bound to `$hrv` is resolved at compile time and is not re-read during the ride.

### 2.10 Analysis (ADR-0009) and FIT

- **Planned vs ridden per instance:** reps ridden, the reason (`condition_met` with the second and HR value at which
  it latched; `max_reached`; `signal_lost`; `rider_end_set`; `skipped`), from the `ride_edit` log and laps. Dropped
  reps are `until_met`, not `skipped`. Completion, outcome and "on target" count only ridden blocks, so a set that
  ended on its condition is **completed as planned**.
- **A new set statistic** (ADR-0009 §2.4): "reps to trigger" and "time to trigger" for rides of the same workout. It is
  shown as a trend with **no verdict**, as decoupling is (ADR-0009 owner decision 13): HR on a given day depends on
  heat, sleep and caffeine, so fewer reps to 170 bpm is not on its own a fitness signal.
- **FIT activity export** (#257) writes laps as ridden, so a ranged set is just its ridden reps; nothing changes.
  A future **FIT workout** export (not planned) maps a ranged repeat to `repeat_until_hr_greater_than`
  with `min` and `max` dropped: FIT has no min/max pair (§1.3), so the export would be lossy and must say so. A FIT
  workout import of `repeat_until_*` must ask for bounds, since this ADR refuses an unbounded set.

### 2.11 Errors, #732 and #699

- New `DslErrorKind`s, each with a span: `RangeWithoutTrigger` (at the range), `TriggerWithoutRange` (at the
  trigger), `DuplicateTrigger` (the second trigger), `InvalidRepRange { min, max }` (at the range). Examples:

  | text | message | highlighted |
  | --- | --- | --- |
  | `3..10x(30s 120%, 15s 50%)` | A rep range needs an end condition, e.g. 3..10x[hr>=170](…) | `3..10x` |
  | `10x[hr>=170](30s 120%)` | 'hr>=170' needs a rep range, e.g. 3..10x[hr>=170](…) | `hr>=170` |
  | `5..5x[hr>=170](30s 120%)` | A rep range needs min below max (5..5); write 5x(…) for a fixed count | `5..5x` |

- **#732** gains vocabulary, not a new tool: `..x` after a count (`$lo..$hi x` with
  variables), `hr>=` in repeat options, and "did you mean" for `hr=>170`, `hr>170` and `$lo..$hix` (suggest `hr>=170`
  and `$lo..$hi x`). An `hr<N` in repeat options gets its own message: "a set ends on `hr>=N`; for a recovery, use the
  step end `hr<N min..max`".
- **#699** may use ranged sets in template families. A provider still returns settings, never text that skips the
  gates.

## 3. Alternatives considered

- **(B) Starlark generator layer, (C) script replaces the DSL:** §2.1. Rejected on round trip, attack surface for AI
  output, a second toolchain beside #732, and cost. Under both, the owner's conditional still needs §2.3.
- **A `while`/`until` construct with no bounds** (FIT's shape): rejected. A lost strap would leave the length undefined,
  the gates could not run on a known maximum, and the Ready sheet could not state a length.
- **A step-level "ride until HR ≥ 170" (like `hr<`) instead of a repeat:** it cannot express "intervals of fixed time
  … until": the condition spans several reps of work and rest.
- **Compile at `min`, append reps at run time** (like `repeat_once`): the gates would validate less than may be ridden.
  It breaks §17.1's subsequence invariant and §17.3's "an edit cannot create a target". Expanding to `max` and
  suppressing keeps both.
- **Ending the set mid-rep when the trigger holds:** cuts a work interval at an arbitrary second, and the rep count
  stops meaning anything for analysis. Only `!last`'s final rest is cut, because cutting it is the purpose of `!last`.
- **HR loss falls back to `max`** (as `hr<` does): for a work set that is the bound with **more** work, exactly when the
  app has lost its view of the rider's effort. Rejected by §2.5's principle.
- **Smoothing HR (moving average) instead of a 5 s hold:** adds lag and a tuning constant. The hold rejects the same
  artefacts and is exact to test.
- **An expected length from a model now:** no data yet. A guess would show as fact on the Ready sheet. A range is
  honest, and ADR-0009's history can add an estimate later.

## 4. Consequences

- The owner's structure is writable in one line and rides safely: bounded, validated at its worst case, ending on HR.
  It falls back to less work if the strap drops.
- **No new language, no new dependency.** ADR-0008 is implemented as accepted, unchanged. A pin across a ranged set's end
  is refused (§2.2), so a ramp next to such a set needs its power written on that side.
- The domain contract changes: `RepeatNode.until`, `FlatBlock.ranged`, `CompiledWorkout.{ranged_groups, tss_range}`, new
  `DslErrorKind`s and `ValidationKind`s. The TS bindings are regenerated. Stored workouts and snapshots deserialise
  unchanged.
- DESIGN §17 gains a suppression kind (`until_met`), an actor (`plan`) and a refusal (`ranged_repeat`). The amendment
  text lands with the engine step.
- Hard: a script user cannot write a generator program. §2.1 names the evidence that would reopen it.

### 4.1 Implementation issues, in order (filed on acceptance)

1. ADR-0008 implementation (#694), as accepted. Prerequisite for `Num` in the new fields (or `f64` first, `Num` with
   ADR-0008).
2. #240 engine step (overlay) and #224 (end rules), with #224 adopting §2.4's HR validity and §2.5's loss principle.
3. Domain: grammar, model, canonical printing, errors, compile at max, `ranged_groups`, `tss_range`, the two new
   validations, the `until` evaluator.
4. Engine and core: decision points, `until_met` edits and their log rows, the `ranged_repeat` refusal, status fields
   for the sub-line.
5. App: hatched optional reps, the sub-line, Ready-sheet ranges and the no-HR note. Design-harness fixtures.
6. Analysis (ADR-0009): per-instance outcome, the "reps to trigger" set statistic.
7. #732 vocabulary and "did you mean" entries; DSL.md grammar and examples.

### 4.2 Test plan (for the implementation issues)

- **Round trip (properties):** the generators of DSL.md and ADR-0008 extended with ranged repeats (nested, with
  progression and `!last`, `Num` bounds). `parse(print(t)) == t`, printing idempotent. Every existing golden text prints
  byte-identically.
- **Compile:** `compile(ranged)` equals `compile` with `count = max` in every field except the new ones. `tss_range`
  is the TSS of the all-min and all-max fixed-count compiles, sorted (`lo <= hi`); without ranged repeats it is `None`
  and its two ends are `[tss, tss]`. `total_range_s[0]` equals the all-min length. Generation includes short hard blocks
  around short reps, where the pair inverts before sorting. Goldens show that a count in between can land outside
  the pair (§2.8: it is not a bound). This replaces a containment property that was false.
- **Evaluator (properties and goldens):** latch only after 5 consecutive valid, watched seconds; a NaN, paused or rest second
  resets the run.
  HR at the trigger before rep `min` never latches; a latch in rep `min` ends the set at `min` (with `!last`, a latch inside rep `min`'s
  last child counts one rep later, §2.5). Never past `max`. HR lost at a decision point past `min` → ends there. HR ≥ the
  trigger during reps before `min`, or during rests, never latches. `!last`: the dropped child is never started, and a
  latch inside a work-block last child counts at the next decision. The verdict depends only on the input seconds (replay equality).
- **Overlay:** for generated ranged workouts and HR traces, the ridden sequence is a subsequence of the compiled one,
  ends of reps only (never a partial rep, except `!last`'s child), and `effective` after `until_met` equals compiling
  with the ridden counts, phases aside (#698).
- **Engine scenarios** (simulator, `VirtualClock`): the owner's example with a `SimHeart` that crosses 170 at rep 2, 5
  and never. A strap loss in rep 4. A loss during rep 2 that returns. Pause inside the 5 s hold. End set below `min`.
  `repeat_once` refused `ranged_repeat`.
- **Pins (§2.2):** the three `PinAcrossRangedRep` goldens (kind, node, message), the unaffected cases of §2.2 compiling
  as ADR-0008 says, and an overlay property: for generated ranged workouts with pins, every ridden block's targets equal
  a compiled block's (no target is created by an early end).
- **Errors:** each row of §2.11 (kind, message, span), and `PinAcrossRangedRep` / `TriggerOutsideRange` /
  `TriggerNotWatched` (kind, severity, node).

## 5. Open questions

None blocking. The owner items above are the questions. Anything the review adds is filed and linked here before
acceptance.

| Question | Issue | Milestone |
|---|---|---|

## 6. References

Checked 2026-11-27.

- starlark-rust README (Meta): https://github.com/facebook/starlark-rust (determinism, "do _not_ aim for API stability",
  "do _not_ aim for minimal dependencies"; recursion as an extension). Last push 2026-11-25, not archived.
- starlark-rust `Evaluator` (`starlark/src/eval/runtime/evaluator.rs`, main at blob `b8f6d6ac`): `set_max_tick_count`,
  `set_max_heap_size` (its doc: "should in general not be considered secure against truly malicious code", and
  "best-effort"), `set_max_callstack_size`, `set_check_cancelled`.
- crates.io API: `starlark` 0.14.3 (2026-11-21, Apache-2.0, 695 202 bytes, 37 non-optional dependencies); `rhai`
  1.27.0 (2026-10-21, MIT OR Apache-2.0); `mlua` 0.12.3 (MIT, a C Lua runtime, not considered).
- Starlark language spec: https://github.com/bazelbuild/starlark/blob/master/spec.md
- Garmin Edge manual, Repeating Workout Steps (Repeat Until):
  https://www8.garmin.com/manuals/webhelp/GUID-D9E9CF32-5A89-4140-8B6A-0A61633E397F/EN-US/GUID-138B7254-37CB-49E6-A9D2-CA3F8BAEC4CE.html
- Garmin FIT SDK, Workout file type (`repeat_until_hr_greater_than`, `repeat_hr`, active-steps rule):
  https://developer.garmin.com/fit/articles/file-types/workout.html
- intervals.icu forum, Workout Builder: Duration types: https://forum.intervals.icu/t/workout-builder-duration-types/69924
- intervals.icu forum, Workout builder: https://forum.intervals.icu/t/workout-builder/1163
- Zwift workout file reference (community): https://www.github.com/h4l/zwift-workout-file-reference/blob/master/descriptions.yaml
- TrainerRoad, Adaptive Training Overview: https://support.trainerroad.com/hc/en-us/articles/4404060687387-Adaptive-Training-Overview
- In repo: `docs/DSL.md`; `crates/crank-domain/src/workout/{model,dsl,compile,compiled}.rs`;
  `crates/crank-engine/src/engine.rs` (block sequencer); ADR-0001 §2, §5; ADR-0002 §6, §7; ADR-0008; ADR-0009 §2.3,
  §2.4; DESIGN §7.1, §17, §19; `deny.toml`.
