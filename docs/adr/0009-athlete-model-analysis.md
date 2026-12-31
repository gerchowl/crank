# ADR-0009: Athlete model, post-ride analysis executor, ride analysis, comparison and set statistics

- **Status:** Accepted (owner, 2026-11-24; decisions 1–7 and 9–19 as written, decision 8 amended: FTP may also be
  proposed down, on evidence of inability only; not implemented)
- **Date:** 2026-11-22
- **Issue:** filed on acceptance (owner request 2026-11-22; the brief is this ADR's §1)
- **Related:** ADR-0001 §2 (crate boundaries), §4 (contract), §6 (persistence), §9.4 (lock-less writers); ADR-0002 §7.8
  (on target); ADR-0004 (threshold test, Proposed, branch `docs/486-threshold-test-decision`); ADR-0008 (DSL);
  `spec/ONBOARDING.md` §2–§5; DESIGN §5.5, §5.6, §5.9, §18.3; knowledge pack 01, 02, 03, 06, 08, 09, 13;
  #18, #106–#109, #113, #247, #257, #570, #582, #586, #599, #645, #699

## For the owner

Amended by the owner on 2026-12-14 (#751, "Estimate + warn"): HR-bearing workout steps compile at the prior HR max or a
named fallback, with a warning; decision 5, §2.1.2 "Compile fallbacks", §2.1.4 "HR-bearing steps".

Accepted by the owner on 2026-11-24: decisions 1–7 and 9–19 as written; decision 8 amended at the owner's request
("why not downward on degradation? it's a suggestion after all"). Nothing is implemented yet. The section in brackets
has the reasons and the rejected alternatives.

1. **The athlete model holds eight parameters the rider can see and set**: FTP, CP, W′, Pmax, HR max, LTHR, resting
   HR and weight, each an estimate with ± sd, source, method, date and full history (§2.1.1).
2. **Weight moves into the athlete model** with a history (for W/kg and kJ/kg trends); the single `athlete_profile.weight`
   column is copied over and dropped (§2.1.1, §2.5).
3. **A ride freezes the athlete model at load** (a snapshot stored with the ride). A change in Settings during a ride
   applies from the next ride (§2.1.4).
4. **A ride's IF, TSS and zones always use the snapshot it was ridden with**, never today's values, so editing FTP
   never rewrites history (§2.1.4, §2.2.3).
5. **Priors are explicit**: FTP 250 W ± 25 % (today's constant), CP = the FTP prior, W′ 20 kJ ± 30 %, HR max by
   Tanaka (208 − 0.7 × age) ± 10 bpm, no LTHR or resting-HR prior. **HR zones are never drawn from a prior HR max**:
   the ride shows no HR zone until HR max or LTHR is measured or typed in (§2.1.2). (Amended by the owner 2026-12-14,
   #751, "Estimate + warn": a workout's HR-bearing *steps* are planned at the prior HR max, or a named fallback, and
   say so in a warning; they are not zones, §2.1.4.)
6. **No silent writes to the eight parameters.** Analysis only *proposes*; the rider confirms each proposal. Derived
   baselines that set no prescription (HR at power, usual HR-recovery τ, typical distributions) update on their own,
   versioned and visible (§2.2.5).
7. **Tests and analysis calibrate FTP, CP/W′, HR max and LTHR**, each as a proposal with ± and source that the rider
   confirms (owner ruling 2026-11-22, "HR calibration wanted"): FTP from the ramp test (ADR-0004) and from CP; CP/W′
   from the CP assessment (ADR-0004 "next") and from self-paced rides; HR max from a verified ramp peak and from a
   clean ride peak; LTHR from a 30-min threshold effort (Friel's protocol, a test or a matching ride segment) and from
   steady ERG blocks at threshold. A value typed in Settings wins: it is current until the rider accepts a later
   proposal, and it supersedes every open proposal for that parameter. Resting HR and weight are typed in only
   (§2.1.1, §2.2.4).
8. **FTP may be proposed up and down, always as a suggestion the rider confirms** (amended by the owner 2026-11-24).
   Up: from a valid CP fit ("from your power-duration curve", P8) or a test (P7). Down: only on **evidence of
   inability**, never on the mere absence of hard efforts (a 90-day curve without maximal efforts, as in an endurance
   block, says nothing about decline): a verified test below the current FTP (P7 ramp, P9 CP assessment), repeated
   failed threshold intervals in ERG (P10), or a sustained rise of HR at a fixed power across several rides (P11, the
   weakest, convention). The two ride-evidence proposals (P10, P11) offer a ramp retest beside Accept; P7 and P9 are
   tests themselves and offer none. A test proposal **displaces** an open ride-based FTP proposal (§2.2.4, rows
   P7–P11).
9. **Re-analysing an old ride never proposes over a newer estimate**: a proposal needs a ride newer than the
   parameter's current value (or a current value that is still the prior) (§2.2.4).
10. **ERG seconds never feed the CP fit**: in ERG the power is the target, not what the rider could do; only
    self-paced seconds (free ride, resistance, SIM, a self-paced test) count. Rides recorded before the per-second
    target existed count as self-paced only when the whole ride was (a free or route ride) (§2.2.4, §2.3.2).
11. **The record gains five per-second metrics** (the controlled target, the on-target class, the rider's and the
    coach's adjustment, and a block-end marker) and the ride an end cause, so compliance, per-interval comparison and
    the downward-FTP rules work on stored rides, not only live (§2.3.2).
12. **Fitness / fatigue / form (CTL/ATL/TSB) is shown as a descriptive trend** with the generic 42/7-day constants and
    that label, never as a prediction (§2.3).
13. **Aerobic decoupling is shown with no verdict**: no "under 5 % is good" rule, because no study backs it (§2.3).
14. **Ride categories are derived** from the ridden power (endurance, tempo, threshold, VO2, anaerobic, recovery, test,
    free) in v1; rider-defined tags come later as their own issue (§2.4.3).
15. **History becomes the place for sets and comparison**: a filter bar (date range, workout, category, kind), a stats
    panel for the filtered set (totals, zone time, distributions, MMP envelope, a trend of a chosen metric), a tick
    column to pick rides, and a Compare view for two rides; Review links to "this workout's other rides" (§2.4).
16. **Analysis results are stored** in derived tables keyed by ride and an analysis version, and recomputed in the
    background when the version changes (§2.2.2, §2.5).
17. **ADR-0004 is amended** so its `athlete_confirm_ftp` becomes the generic proposal accept of §2.2.6 (§2.2.4).
18. **A proposal is accepted against the evidence it froze** (the rides, MMP points and analysis version it was
    computed from), so new rides never make it unacceptable; only a version bump, a deleted evidence ride, (for the
    two FTP-from-CP proposals, P8 and P9) a replaced CP estimate, or (for an FTP proposal) displacement by a
    higher-priority FTP proposal makes it stale, and then the executor re-evaluates and may raise a
    fresh one (§2.2.4).
19. **A gap or a pause never fails a ride's analysis**: each metric has its own gap and coverage rule, rolling windows
    never bridge a gap, and a metric below its coverage is shown as missing with the reason (§2.3.1.1).

## 1. Context

Owner, 2026-11-22: "an analysis afterwards — a runtime/executor that would update it [FTP/HR], and being able to set
it manually in the settings", "all the nerd analysis of the done workouts", "comparison of workouts"; and, folded into
part 4 the same day, statistics over a **selection** of rides or **all** rides (filter by date range, workout,
type/tags; totals, distributions, time in zone, MMP over the set, trends) and how the rider selects the set.

### 1.1 What exists today (dev at `dbf9f47b`)

| Area | State | Where |
|---|---|---|
| FTP | a constant, 250 W, written into every library workout's `Workout.ftp` | `crates/crank-core/src/library.rs` `FTP_W` |
| Athlete store | `athlete_estimate (param, value, sd, source, n, updated_at)` exists, append-only by design; **no code reads or writes it**; `athlete_profile.weight` exists, unused | `migrations/0001_initial.sql`, ADR-0001 §6 |
| Athlete inputs to the ride | #247 (open): resolve CP, W′, τ onto `RideSetup`; `compile.rs` `reserve_diagnostic` uses CP = the workout's FTP and a hardcoded W′ of 20 kJ (the 280 W in #247's text is the simulator rider's default FTP, `sim/core.rs` `SimRider`, not a compile constant) | #247 |
| HR references | `app/src/athleteHr.ts` placeholder: LTHR and HR max are always `null`, nothing sets them; the HR-zone tables live in `app/src/ride/hrZone.ts` | #586, #645 |
| Settings → Athlete model | lists HR max and LTHR as "Not set"; estimates, ± and override are #113 | DESIGN §5.9 |
| Stored ride summary | `RideSummary { duration_s, avg_power_w, np_w, avg_hr_bpm, kj, blocks[planned_s, planned_w, actual_s, actual_w] }`, written at finish | `dto.rs` `RideSummary`, `recorder.rs` `summarize` |
| TSS / IF of a ride | missing (#570); the *compiled workout* has planned TSS, IF and `time_in_zone_s` (Coggan 7 zones at 55/75/90/105/120/150 % FTP) | `compiled.rs` `CompiledWorkout`, `compile.rs` |
| Per-second record | 1 Hz `power, cadence, speed, hr, workout_s` plus `block`, `f32` in 60 s chunks, NaN = no data, an `estimated` bitmask | `record.rs` `METRICS`, `ride_chunk` |
| Controlled target per second | **not recorded**; on-target is counted live per lap only (`StreamCompliance { counted_s, within_s, excluded_s }`) | `lap.rs` `LapStats`, `stream/types.rs` `StreamCompliance` |
| Laps | computed live by the engine (#12); the `lap` table exists but **nothing writes it** | `lap.rs`, `0001_initial.sql` |
| HR recovery | per-block fit (`hr_recovery.rs`), `recovery` table exists, not yet written by the core | ADR-0001 §6 |
| Domain metrics | `normalized_power`, `histogram_from`, `heatmap_from`, `mmp_from`, `wbal_series`, HR-recovery fit, rMSSD/DFA-α1 | `crank-domain` |
| Review | name, outcome, traces of the *just ridden* session only (the core returns no stored samples), figures, planned vs ridden per block; items 1–3, 5, 6 of §5.5 are #106–#108 | DESIGN §5.5 "In direction A" |
| History | rides table (Started, Ride, Duration, Work, Outcome); athlete model card, CP trend, PD curve are #109 | DESIGN §5.6 |
| Series to the UI | live stream only; a backfill cursor and pixel downsampling are #599 | ADR-0001 §4.3.10 |
| FIT export | not built (#257) | — |
| Commands | `rides_list`, `ride_summary`; no athlete, analysis or comparison command | `app/src-tauri/src/commands.rs` |

### 1.2 Forces

- `spec/ONBOARDING.md` §3: every athlete parameter is an estimate with uncertainty and provenance; the coach is
  conservative in proportion to the uncertainty.
- **Owner rulings of 2026-11-22 on ADR-0004** (being finalised on `docs/486-threshold-test-v2`): the ramp test first,
  a CP assessment next; FTP ± 8 % as a convention floor; **HR calibration wanted**: tests and analysis estimate HR max
  and LTHR with ± and source, the rider confirms before anything is written, and manual entry in Settings wins; the
  safety stop at HR max + 5 bpm for 10 s uses a measured or self-reported HR max; a rider over 45 may test after an
  acknowledgement. This ADR matches them.
- ADR-0004 §2.5: a value that rescales every workout is never written without an explicit confirm, and the confirm
  recomputes in the core so a UI can never write a value the core did not derive. This ADR generalises that rule.
- The knowledge pack separates evidence from convention. FTP is not a physiological threshold (03); TSS/CTL are
  conventions with intensity-dependent behaviour (13, [vanerp2019]); the 5 % decoupling rule has no supporting study
  (09); ERG rides carry little maximal-power signal (01).
- ADR-0001 §6: the store crate owns the schema, migrations are forward-only, the review and analytics views are
  relational queries over rides. §9.4: only the lock holder writes ride data.
- Everything stays on the machine (ADR-0001 §7).

## 2. Decision

The four parts ship in order; each is useful when the parts before it have landed.

### 2.1 Part 1: the athlete model and manual settings

#### 2.1.1 Parameters

| Param (`AthleteParam`) | Unit | Used by | Sources allowed |
|---|---|---|---|
| `ftp` | W | % FTP → W at load, power zones, IF/TSS, generation (#699) | prior, self_report, test, rides, imported |
| `cp` | W | W′bal, coach (#247), kJ above CP | prior, self_report, test (the CP assessment), rides, imported |
| `w_prime` | J | W′bal, coach (#247) | prior, self_report, test (the CP assessment), rides, imported |
| `pmax` | W | OmPD fit (#18), MMP model display | self_report, rides, imported |
| `hr_max` | bpm | HR zones (5 zones), ADR-0004 HR safety stop (non-prior only) | prior, self_report, test (ramp peak), rides (clean peak), imported |
| `lthr` | bpm | HR zones (Friel 7, wins over HR max, DESIGN §18.3) | self_report, test (30-min effort), rides (threshold segment or steady ERG block), imported |
| `hr_rest` | bpm | display; HR reserve later | self_report, imported |
| `weight` | kg | W/kg, kJ/kg (durability §2.3) | self_report, imported |

`test` means a result of a dedicated assessment ride (ADR-0004); `rides` is ONBOARDING's name for "from analysis of
ordinary rides". Each method behind a `test` or `rides` value, with its evidence or convention status, is in §2.2.4.

The two τ of ONBOARDING §3 (`tauRecovery`, `wbalRecoveryTau`) and `hrAtPower` are **derived baselines** (§2.2.5), not
rider-set parameters. `lt1Hr`, `durability` and `economyByCadence` wait for the issues that compute them (#18).

**Estimate** (`crank-domain::athlete`, pure):

```rust
pub struct Estimate {
    pub id: i64,                 // the row; stable, referenced by rides and proposals
    pub param: AthleteParam,
    pub value: f64,
    pub sd: f64,
    pub source: Source,          // Prior | SelfReport | Test | Rides | Imported (ONBOARDING §3 names)
    pub method: String,          // "prior_v1", "manual", "ramp_v1_0.75", "peak_hr_v1", "cp_ols_v1", …
    pub ride_id: Option<String>, // the ride the value came from, if any
    pub proposal_id: Option<i64>,// the accepted proposal that wrote it, if any
    pub n: u32,                  // number of efforts or rides behind it
    pub updated_at: i64,         // UTC seconds
}
```

History is append-only: the current value of a param is its latest row; a manual change, an accepted proposal or a
revert each add a row. **Revert** ("go back to 287 W from 3 March") adds a copy of the old row with source and method
kept and a new `updated_at`, so the history shows what happened.

**Plausibility bounds** (convention; a value outside is refused with `InvalidInput`, never clamped): FTP and CP 50–600 W;
W′ 2–60 kJ; Pmax 200–2500 W; HR max 120–230 bpm; LTHR 100–220 bpm and below HR max when both are set; resting HR
30–110 bpm; weight 30–200 kg; sd > 0 and ≤ 50 % of the value.

#### 2.1.2 Priors

`crank-domain::athlete::prior` holds the priors as named constants, each documented; they replace the hidden
constants (`library.rs` `FTP_W`, the CP and W′ in `compile.rs`, #247's fallbacks):

| Param | Prior | sd | Class |
|---|---|---|---|
| `ftp` | 250 W (today's constant) | 25 % | convention |
| `cp` | the FTP prior's value | 25 % | convention; on average CP sits 7 ± 13 W above a 20-min FTP [K21], too small to encode in a prior this wide |
| `w_prime` | 20 kJ (today's `compile.rs` value) | 30 % | convention |
| `hr_max` | 208 − 0.7 × age (needs the age; none without it) | 10 bpm | evidence: [T01] meta-analysis, 351 studies; individual error near ±10 bpm |
| `lthr`, `hr_rest`, `pmax`, `weight` | none | — | unknown is shown as "Not set" |

**Compile fallbacks** (amended by the owner 2026-12-14, #751). Two named constants of `athlete::prior` stand in for an
unset value **only when a workout is compiled** (§2.1.4 "HR-bearing steps"). They are not priors: no row holds them,
`athlete_model` shows the parameter as unset, and they are never a zone reference.

| Constant | Value | Used when | Class |
|---|---|---|---|
| `HR_MAX_FALLBACK_BPM` | 190 bpm | HR max is unset (no row and no age, so no Tanaka prior) | convention: the compiler's old reference value; Tanaka's estimate for a 25-year-old, so above most adult riders' HR max |
| `HR_REST_FALLBACK_BPM` | 60 bpm | resting HR is unset (it has no prior) | convention: the bottom of the adult normal range of 60–100 bpm [AHA]; above the compiler's old 50 bpm |

Both sit on the safe side. A higher HR max or resting HR plans fewer watts for a bpm target and a longer `hr<`
recovery, so the plan does not overstate the load of a rider whose values are unknown. The engine steers an HR step
from live HR in any case (ADR-0002 §7 item 7).

A prior is never a zone reference: the HR zone of DESIGN §18.3 reads only a non-prior `lthr` or `hr_max`, so a new
rider sees no HR zone rather than a zone that can be 10 bpm off. ADR-0004 §2.6 already refuses to stop a test on a prior
HR max for the same reason. Onboarding's self-reported numbers (ONBOARDING §1 item 3) are `self_report` rows with the
sd of their stated origin (ramp or 20-min test 8 %, app estimate 10 %, guess 20 %; convention, the 8 % is ADR-0004's
floor).

**No time decay of the value in v1.** An estimate keeps its value and sd; its age is shown, and after 6 weeks it is
drawn stale (DESIGN §5.6). ONBOARDING's half-life is a property of the CP fit window (§2.2.4 uses 90 days), not a
silent change of the stored value.

#### 2.1.3 Settings → Athlete model (#113, DESIGN §5.9)

One row per parameter: value ± sd, source and method in words ("ramp test, 3 Mar", "typed in", "not measured yet"),
age, a stale mark, and **Edit**. Edit opens the row's draft (the settings-draft primitive #90): value, optional ±
(default by param: the self-report sd of §2.1.2 "guess" origin unless the rider picks one), Save, Cancel. **History**
per row lists every value with its source and date and a **Use this value** (revert). Open proposals (§2.2.4) show at
the top of the section with Accept and Dismiss.

Core commands (one per facade method, `ApiError` only):

| Command | Does | Refuses |
|---|---|---|
| `athlete_model()` | the current estimate per param, the prior for unset ones, open proposals | — |
| `athlete_set(param, value, sd?)` | appends a `self_report` row and marks every open proposal touching that param `superseded` (§2.2.4 "Manual entry wins") | `InvalidInput` (bounds, `lthr ≥ hr_max`, a non-finite value) |
| `athlete_history(param)` | every row, newest first | `InvalidInput` (unknown param) |
| `athlete_revert(estimate_id)` | appends a copy; supersedes the param's open proposals as `athlete_set` does | `NotFound`, `InvalidInput` (a prior row: revert to the prior is "Clear", below) |
| `athlete_clear(param)` | appends a row of source `prior` with the current prior (or marks the param unset when there is no prior); supersedes the param's open proposals as `athlete_set` does | `InvalidInput` |

`athleteHr.ts` is replaced by a read of `athlete_model()`; its signature (`useAthleteHr`) stays, as its header promises.
The DESIGN §5.9 amendment comes with the app issue.

#### 2.1.4 Where the model is read, and what a ride records

- **At `ride_load`** the core resolves an `AthleteSnapshot { ftp, cp, w_prime, pmax, hr_max, lthr, hr_rest, weight }`
  (each `Resolved { value, sd, source, estimate_id }` or unset) from the store, once.
- **Workouts stay in % FTP.** The library and stored workouts are compiled at load with the snapshot's FTP: the
  `Workout.ftp` the core passes to `compile_workout` comes from the snapshot, never from `FTP_W` (removed).
  `workout.ftp_at_creation` stays informative (the editor's preview at creation time).
- **HR-bearing steps** (amended by the owner 2026-12-14, #751, "Estimate + warn"). An HR target (`140bpm`) and an
  `hr<N` recovery end compile with the snapshot's HR max, resting HR and weight (`AthleteSnapshot::compile_options`),
  never with hidden constants. HR max is the measured value, else the Tanaka prior, else `HR_MAX_FALLBACK_BPM`.
  Resting HR is the measured value, else `HR_REST_FALLBACK_BPM` (§2.1.2). An unset weight stays unset, never 0.
  - If the workout has an HR-bearing step and either value is not measured, it carries one warning
    (`HrReferencesAssumed`) that names the values: "HR plan assumes HR max 180 (estimated) / resting 60 (default)".
  - The `hr<` range check (`RecoveryTargetOutsideRange`: the target at or below resting HR, or at or above HR max) is
    an **error** only against a measured bound, and a **warning** against a prior or a fallback. An error refuses the
    save and the load, as before.
  - ADR-0010's `TriggerOutsideRange` (`hr>=N`) is "the same check" and follows the same rule.
  - This is not a zone: decision 5 stands, and HR zones never come from a prior HR max.
- **Zones.** Power zones (Coggan 7, `compile.rs`) use the snapshot FTP; HR zones use the snapshot's non-prior LTHR,
  else HR max, through the domain tables of #645. The live ride reads its zones from the loaded ride (the snapshot),
  not from Settings, so the live label and the stored ride agree.
- **The ride stores the snapshot** (`ride.athlete_json`, §2.5) next to `workout_json` and `compiled_json`. Every
  per-ride analysis reads it; a later change to the model never changes a stored ride's IF, TSS or zone times.
- **Workout editor previews** (planned TSS, watts) use the current model, labelled with the FTP they assume.
- **#247** becomes the core half of this: it resolves CP, W′ and τ from the same snapshot onto `RideSetup.athlete`.
- Rides recorded before the snapshot existed have `athlete_json` NULL: IF/TSS fall back to the FTP inside their
  `workout_json` (`Workout.ftp`, which is what they were ridden at); HR zone times are not computed for them.

### 2.2 Part 2: the post-ride analysis executor

#### 2.2.1 Shape

- **`crank-domain::analysis`** (new, pure, no I/O): `analyse(input: &RideInput) -> RideAnalysis`, where `RideInput`
  holds the decoded per-second record, the compiled blocks, the snapshot, the ride kind and the start time. Every metric
  of §2.3 is a function here, with its validity rule. `ANALYSIS_VERSION: u32` is the version of the whole output.
- **`crank-core::analysis`** (new): the executor. One worker task, fed by an `mpsc` of ride ids, runs each analysis on
  a blocking thread (`spawn_blocking`), reads through the store's reader pool and writes through its single writer
  (ADR-0001 §6). Only the process that holds `ride.lock` runs it (the desktop); a lock-less process (CLI, MCP) never
  analyses and reads what is stored (ADR-0001 §9.4).
- **Triggers**, in priority order:
  1. **ride end**: after `finish_ride` (or the recovery that closes a crashed ride as `aborted`) commits, the ride id
     is queued first;
  2. **on demand**: `analysis_rerun(ride_id)` (a Review action, "Recompute"; also the CLI later);
  3. **backfill**: at startup, every ride with no `ride_analysis` row or one whose `version < ANALYSIS_VERSION`,
     newest first. Backfill pauses while a ride is loaded and resumes after it ends; it never delays item 1.
- **Aborted rides are analysed** (their data are intact, ADR-0001 §6) and carry the outcome; their metrics are shown
  with "ended early", and they may raise proposals (a peak HR is still a peak HR).

#### 2.2.2 Idempotence and versioning

- **Per-ride analysis** (`RideAnalysis` and its narrow tables, §2.2.3) is a pure function of (record, compiled
  blocks, snapshot, kind, record version, `ANALYSIS_VERSION`). Recomputing writes the same rows. One ride's derived
  rows are replaced in **one transaction**, so a reader never sees half an analysis.
- **Proposals are not a function of one ride**: a CP fit spans 90 days of rides, and "newer than the current
  estimate" depends on the model. A proposal therefore **freezes its inputs** in `evidence_json` when it is raised,
  and is accepted against that frozen evidence, never against today's window (§2.2.4 "Evidence and acceptance").
- `ANALYSIS_VERSION` is bumped by any change that changes an output (a formula, a validity rule, a bin width). A
  golden test pins it: a committed fixture ride (`crates/crank-domain/tests/fixtures/analysis/`) and its expected
  `RideAnalysis` JSON; changing the output without bumping the version fails the test, and the bump regenerates the
  fixture (the same pattern as the `following-model` fixture, AGENTS.md).
- A version bump re-runs the backfill; per-ride IF/TSS do not change with the model (§2.1.4), so a model change
  triggers nothing. **Set-level** results (the 90-day CP fit, derived baselines, trends) are not stored per ride; they
  are computed on read from the per-ride tables (§2.4.4) or recomputed after each analysis (baselines, §2.2.5).

#### 2.2.3 Storage

Derived tables (migration `0006`, §2.5), all keyed by `ride_id` and removable without losing anything the record holds:

| Table | Holds | Why a table |
|---|---|---|
| `ride_analysis` | `ride_id`, `version`, `status` (`ok` / `failed`), `error`, `computed_at`, `metrics_json` (the full `RideAnalysis`) | one row per ride; what Review reads |
| `ride_metric` | `(ride_id, metric) → value`, scalar metrics only (§2.3) | SUM/AVG/trend over a set in SQL |
| `ride_mmp` | `(ride_id, duration_s) → watts, start_s, self_paced` (amended, #719: `(ride_id, curve, duration_s)`, `curve` `all` or `self_paced`: the analysis's two curves, so an ERG window that beats a self-paced effort does not hide it from the fit, #718) | MAX per duration over a set; the CP fit |
| `ride_zone_time` | `(ride_id, scheme, zone) → seconds`; schemes `power_coggan7`, `hr_friel7`, `hr_max5` | zone time over a set |
| `ride_hist` | `(ride_id, metric, bin_lo) → seconds`; fixed bins: power 10 W, HR 5 bpm, cadence 5 rpm | distributions over a set add up only with fixed bins |
| `lap` (exists) | per-interval stats, written by the executor (§2.3.2); amended, #719: one row per ridden interval in ride order, `stats_json` the whole interval, its session span the interval's riding and paused seconds, its workout positions the last recorded before it and the last in it | comparison per interval |

`metrics_json` and the narrow tables are written from the same `RideAnalysis` in the same transaction; the narrow
tables are projections, never a second computation.

#### 2.2.4 Proposals

A proposal is a value the analysis derived for one of the eight parameters; nothing changes until the rider accepts it.

| # | Param, source (`method`) | Fires when | Proposed value, sd | Class |
|---|---|---|---|---|
| P1 | `hr_max`, test (`ramp_peak_hr_v1`) | an assessment ride that ended `Exhausted` (ADR-0004 §2.4) with a valid result, and its HR gap-free over the last 3 min of the ramp with no step > 15 bpm between seconds | the peak 5 s mean HR, rounded; sd 3 bpm. Proposed when above the current value, **or** when the current value is the prior (a verified maximal effort beats an age formula even when lower) | an observed peak is a lower bound of HR max (definition); a ramp to exhaustion usually ends within a few bpm of it, so sd 3 bpm and the replace-the-prior rule are convention |
| P2 | `hr_max`, rides (`peak_hr_v1`) | any ride's peak 5 s mean HR exceeds the current `hr_max` (prior or not), the HR clean around the peak (no step > 15 bpm between seconds in the 30 s before it, ≥ 90 % HR coverage in that window) | the peak, rounded; sd 2 bpm | lower bound (definition); the 5 s mean and the step guard are convention against strap artefacts |
| P3 | `lthr`, test or rides (`lthr_friel30_v1`) | a 30-min self-paced continuous effort: an LTHR test ride (with the self-paced test ADR) or a ride segment of ≥ 30 min, all self-paced, VI ≤ 1.05, mean power ≥ 95 % of the snapshot FTP, ≥ 95 % HR coverage | mean HR of the last 20 min; sd 4 bpm | convention: Friel's field protocol [Fr]; no validation against a lactate threshold is cited |
| P4 | `lthr`, rides (`lthr_erg_steady_v1`) | an ERG block at 95–105 % of the snapshot FTP lasting ≥ 12 min, decoupling valid on it (§2.3.1) and below 5 %, ≥ 95 % HR coverage, HR on-kinetics excluded (first 5 min) | mean HR of the block after its first 5 min; sd 5 bpm (wider: it inherits FTP's error) | convention, weaker than P3: HR at threshold power holds only as far as FTP does (03: FTP ≠ threshold); the 5 % is a validity gate here, not a verdict |
| P5 | `cp` + `w_prime`, test (`cp_assessment_v1`) | a valid CP assessment (its own ADR, ADR-0004 "next") | the fit of its efforts, as below | evidence [L22, leo2021] |
| P6 | `cp` + `w_prime`, rides (`cp_ols_v1`) | a self-paced MMP point of this ride between 2 and 15 min exceeds the current CP model's prediction `CP + W′/t` by more than 2 sd of the prediction | CP and W′ from the 90-day fit below, each with its standard error | evidence for the model and the effort range [L22, leo2021]; the 2 sd trigger is convention |
| P7 | `ftp`, test (`ramp_v1_0.75`) | an assessment ride with a valid ramp result (ADR-0004 §2.5) | ADR-0004's value, sd 8 % (the owner's convention floor) | as ADR-0004 |
| P8 | `ftp`, rides (`ftp_from_cp_v1`) | the current CP estimate came from P5 or P6 (n ≥ 3 efforts, relative se ≤ 5 %) and exceeds the current FTP by > 5 %. Its triggering `ride_id` is that CP estimate's `ride_id`; P8 is not raised when it is NULL (a deleted ride) | the CP, sd = the fit's se combined with the 13 W spread of [K21] | convention: CP ≈ FTP on the mean with wide LoA [K21]; **upward only**: a ride-based CP fit only rises (P6 fires only when a point beats the model), and a missing effort is no evidence of decline (owner decision 8) |
| P9 | `ftp`, test (`ftp_down_from_cp_test_v1`) | the current CP estimate came from a CP assessment (P5, source `test`) and is below the current FTP by > 5 %. Its triggering `ride_id` is that CP estimate's `ride_id`; not raised when it is NULL | the CP, sd as P8 | convention as P8 (CP ≈ FTP on the mean [K21]); downward from a **test** only, never from a ride-based fit |
| P10 | `ftp`, rides (`ftp_down_failed_intervals_v1`) | ≥ 3 rides within 28 days, each with ≥ 1 **failed threshold interval**: an ERG work block whose planned target (before any adjustment) is ≥ 90 % of the snapshot FTP, planned ≥ 3 min, that is **evidence** (below) and **failed** (below). Excluded rides: `record_version` < 2, power coverage below §2.3.1.1's minimum, an unwell day (§2.5), `end_cause` `safety`, rides before FTP's `updated_at` or before the last dismissal of a P10 (§ "Downward FTP proposals"). No completed threshold block of the same rides offsets it | FTP × the median, over the failed blocks, of (mean power over the block's counted seconds ÷ the mean of the per-second **reference targets** over the same seconds), rounded; a second's reference target is its planned target with only the coach's adjustment at that second applied (`planned × (1 + adj_coach_pct/100)`), never the rider's ±, so a coach change mid-block weighs each part by its counted seconds; so a rider who lowered by 10 % and held the lowered target gives a ratio of ≈ 0.90, not 1.00. At most −10 % per proposal; **never raised when the value is ≥ the current FTP** (e.g. blocks ended early at full power: evidence of not lasting, not of a lower FTP); sd 8 % | convention: the 30 %, 80 %, 3 rides, 28 days and −10 % cap are this ADR's; failing a prescribed target repeatedly is direct evidence the prescription is too high, but not of how much |
| P11 | `ftp`, rides (`ftp_down_hr_at_power_v1`) | ≥ 4 rides within 28 days whose first and last are ≥ 14 days apart, each with a steady ERG block at 85–105 % of the snapshot FTP lasting ≥ 10 min, whose mean HR after its first 5 min exceeds the HR-at-power baseline (§2.2.5) at that power by ≥ 5 bpm, with decoupling valid on the block and ≥ 95 % HR coverage; the block is evidence by P10's rule **and** has no rider adjustment at all (`adj_rider_pct` = 0 at every riding second: P11 measures HR at a fixed power, so even a small − or + disqualifies the block); the same ride exclusions as P10, `record_version` ≥ 2 included; never raised when its value is ≥ the current FTP. **Baseline:** P11 computes its own HR-at-power comparison from the 90 days that end just **before** the first counted ride starts (the §2.2.5 rule over that window; none of the counted rides is in it), frozen in the evidence. A block whose 10 W band has fewer than 20 min of steady seconds from ≥ 3 rides in that window is not evidence (no interpolation from neighbouring bands) | FTP × the median, over the blocks, of (block power ÷ the baseline power that gave the block's HR), rounded; at most −10 % per proposal; sd 10 % | **convention, the weakest trigger**: HR at a fixed power rises with heat, dehydration, cadence and fatigue as well as with lost fitness (09); 5 bpm is above the ~3 bpm day-to-day noise of submaximal HR [lamberts2009]; the several-ride, several-day rule is what keeps it from reacting to one hot day |

**Downward FTP proposals** (owner decision 8, amended 2026-11-24):

- **Inability, never absence.** P9–P11 and a lower P7 are the only ways FTP is proposed down. No rule reads a
  missing effort as decline: P6 and P8 can only go up, and a ride with no threshold work counts for nothing in P10 or
  P11. P7 (the ramp) proposes its result whether it is above or below the current FTP.
- **When a block is evidence** (P10, P11), from the record of §2.3.2 (`record_version` ≥ 2): the block ran in ERG;
  it has no trainer-loss, paused, suspect or not-following second (classes 6–8, and no trainer-loss gap); its counted
  seconds (classes 1–3) are ≥ 80 % of its riding seconds; and it was ridden for ≥ 80 % of its planned duration, unless
  the rider ended it (below). A class-0 second inside an ERG block (no target yet, e.g. before the first target is
  commanded at the block's start) is treated like an excluded second: never failure, and not counted, so many of them
  make the block no evidence through the 80 % rule. A ride that ended `forced` or `recovered` (`end_cause`, §2.3.2 "Ride end cause") makes
  the block it ended no evidence. A coach adjustment (`adj_coach_pct ≠ 0`) keeps the block as evidence, measured against the eased target
  the rider was given; a rider + (`adj_rider_pct` > 0 at any riding second) makes the block no evidence; a rider − of
  5 % or more is a failure ("lowered", below); a rider − **under** 5 % leaves the block ordinary evidence: "not held"
  is judged against the given (lowered) target the rider saw, and the value's ratio uses the reference target, so the
  small lowering still shows in it.
- **When an evidence block failed** (P10): any of
  1. **not held**: counted seconds below the target (class 2) are ≥ 30 % of its counted seconds;
  2. **ended by the rider**: a skip or end-set (`block_end` 2 or 4) or the rider's End (`block_end` 3 with the
     ride's `end_cause` `rider_end`) before 90 % of its planned duration, with ≥ 60 s ridden and ≥ 80 % of those
     seconds counted;
  3. **lowered by the rider**: `adj_rider_pct` ≤ −5 at any riding second of the block.

  Seconds the engine excludes from on target are **never** failure: settling (class 4), a §7.4 low-cadence release
  and its automatic re-engage (class 5), a pause (6), and the trainer's `suspect` / `not_following` verdicts (7, 8;
  ADR-0002's `not_following` is the *trainer* not confirming the commanded target, a device or link fault, not the
  rider). A release and re-engage only shrinks the counted seconds; if that drops them below 80 %, the block is not
  evidence. Over-target seconds (class 3) are never failure.
- **What the text offers.** A downward proposal says what it is based on. Only the ride-evidence proposals, P10 and
  P11, offer the ramp test beside Accept: "Your last 3 threshold sessions fell short (median 92 % of target). Use 268 W as your FTP, or take a ramp
  test (~25 min) to measure it." **Take the test** opens the ramp test card (ADR-0004 §2.7) and leaves the proposal
  open; the test's P7 then **displaces** it (below). P7 and P9 *are* tests and offer no test: a lower result says "Use
  243 W as your FTP? If the test did not feel maximal, keep 255 W and test again on a rested day."
- **One open FTP proposal; priority.** At most one FTP proposal is open. Test proposals (P7, P9) outrank ride
  proposals (P8, P10, P11); within a class the one with the newer triggering ride wins. A new proposal that outranks
  the open one marks it `stale` with `stale_reason = displaced`; a new proposal that does not outrank it is not
  raised. Neither is lost: whenever FTP has no open proposal (the winner was accepted, dismissed, superseded or went
  stale), the executor re-evaluates every FTP rule, P7–P11 (a displaced P7 included), against the current model and
  raises the highest-priority one that fires.
- **Newer only, new evidence only.** P10 and P11 count only rides that started after FTP's current `updated_at`, so
  a new FTP (accepted, typed or tested) restarts the count, **and** after the `decided_at` of the last dismissed
  proposal of the same method, so a dismissal is not followed by the same proposal on the next ride: it takes a fresh
  set of rides (≥ 3 for P10, ≥ 4 over ≥ 14 days for P11). Their triggering `ride_id` is the latest counted ride; the
  frozen evidence holds every counted block. Staleness follows the general rule: `version`, `ride_deleted` (any
  counted ride deleted), `displaced`; P8 and P9 also `cp_replaced`.
- **Capped.** P10 and P11 move FTP by at most 10 % per proposal; a larger drop takes a test or a second proposal
  after the first is accepted.

**The CP fit** (P5, P6): P6 takes, over the last 90 days of `ride_mmp` rows flagged `self_paced` (§2.3.2), the best
point per duration for durations 2–15 min; P5 takes the assessment's efforts. Both require ≥ 3 points spanning at least
2–10 min [L22] and fit `P = CP + W′ · (1/t)` by ordinary least squares (closed form; linear in CP and W′, so no
optimiser and no library is needed; standard errors from the residual variance). Two-point fits are refused (they
always fit exactly and give no error, [leo2021]). The OmPD fit with Pmax (#18) needs a nonlinear optimiser; its issue
does the library search the owner rule requires.

**Evidence and acceptance.** When a proposal is raised, `evidence_json` freezes everything its value was computed
from: the `ANALYSIS_VERSION`; the ride ids and, per ride, the inputs used (P1–P4, P7: the ride's seconds range and
its record version; P5, P6: each fit point as `(ride_id, duration_s, watts, start_s)` and the window's dates; P8, P9: the
CP estimate id it read; P10, P11: each counted block as `(ride_id, block index, given target, mean power, outcome)`
with its counted, below-target and
excluded seconds and its rider and coach adjustments, and, for P11, the frozen baseline window and band values it
compared against); and the values and sds it produced. `athlete_proposal_accept`:

1. recomputes the values from the frozen evidence with the domain function of its method (a pure function of the
   evidence, so the same inputs give the same value);
2. checks the evidence still holds: the analysis version equals the frozen one, every frozen ride still exists with
   the same `ride_analysis.version` (P5/P6: with the same `ride_mmp` watts at each frozen point), and, for P8 and
   P9, the CP estimate it read is still the current `cp`;
3. writes one estimate per proposed value (method, the triggering ride id, n, the proposal id) and marks the proposal
   accepted, in one transaction.

A failed check means the evidence is **stale**. Its causes, each recorded in `stale_reason`: `version` (a version bump
re-analysed the rides), `ride_deleted` (a frozen evidence ride was deleted), `cp_replaced` (P8 and P9: the CP estimate
it read is no longer current, because a CP proposal was accepted or the rider set, reverted or cleared CP),
`displaced` (an FTP proposal displaced by a higher-priority one, §2.2.4 "Downward FTP proposals"). Accept refuses
with `Conflict` and marks the proposal `stale`; the same marking happens eagerly, without waiting for an accept, in the
transaction that causes it, and **only to `open` proposals** (a ride deletion and a CP change mark the open proposals
whose evidence they touch, a CP change both P8 and P9; a version bump marks every open proposal of an older version before the backfill starts).
An `accepted`, `dismissed` or `superseded` proposal never becomes `stale`: it keeps its status, so it is never
re-raised and an estimate's `proposal_id` always points at an `accepted` row. The executor then re-evaluates the stale
proposal's triggering ride (the rules of this section, at the current version and model; for P8 and P9, against the current
CP estimate and its ride; for a displaced proposal, only once FTP has no open proposal) and raises a new **generation** of it if its rule still fires. New rides, and old points ageing out of the 90-day window, do **not** make a proposal stale: it states
what it is based on ("CP 274 ± 6 W from 4 efforts, 12 Aug–3 Nov"), and the rider decides. A proposal older than 30
days says so beside its Accept button (convention), and a newer proposal for the same parameter supersedes it (for
FTP, the priority rule of "Downward FTP proposals" decides instead, and the loser is `displaced`).

**Rules for every proposal:**

- **Never silent.** The only writers of `athlete_estimate` are `athlete_set`/`athlete_revert`/`athlete_clear`
  (self_report or prior), onboarding (prior, self_report), an intervals.icu import (ONBOARDING §2, `imported`), and
  `athlete_proposal_accept`. The store API takes an `EstimateOrigin` enum that only those paths construct; a test
  analyses a ride that triggers every proposal kind and asserts the current model is unchanged.
- **Manual entry wins.** `athlete_set`, `athlete_revert`, `athlete_clear`, an onboarding write and an import write
  each mark every open proposal for that parameter `superseded`, in the same transaction as the new row; accept also refuses (`Conflict`) a proposal raised
  before the parameter's current `updated_at`.
- **Newer only.** A proposal is raised only if the ride started after the parameter's current `updated_at`, or the
  current value is the prior. Backfilling two years of rides does not bury the rider in old peaks.
- **One open proposal per param.** A new one for the same param supersedes the open one (`superseded`); for FTP the
  priority rule of "Downward FTP proposals" applies instead (`displaced`, re-evaluated later).
- **Never raised twice.** Proposals are keyed `(ride_id, method, generation)`. A new generation (`generation + 1`)
  may be raised only when the latest row for `(ride_id, method)` is `stale`, whatever its cause, at the same analysis
  version or a new one; the executor raises none when the latest row is `open`, `accepted`, `dismissed` or
  `superseded`: a superseded proposal lost to a newer value or to a manual entry, and re-raising it would undo that
  (intended).
- **Paired values.** P5 and P6 propose CP and W′ together, as one proposal with two values (`values_json`, below):
  shown together, accepted together (two estimates in one transaction) or dismissed together. "One open proposal per
  param", "newer only" and "manual entry wins" apply to each of its params: a manual W′ supersedes an open CP/W′
  proposal.
- **When the triggering ride is deleted** (no ride-delete command exists today; the issue that adds one must do this
  in the delete's transaction): its proposal rows are deleted with it (`ON DELETE CASCADE`), whatever their status; an
  estimate already accepted from one keeps its value, source, method and n, and its `ride_id` and `proposal_id` become
  NULL (shown as "from a deleted ride"); it is not reverted. Proposals of *other* rides whose frozen evidence includes
  the deleted ride (a P6 fit point) become `stale` with `ride_deleted` if they are `open`, and are re-evaluated as
  above; decided ones keep their status.
- **Shown** on that ride's Review ("Peak HR 194 bpm is above your HR max 188 bpm. Use 194 as your HR max?") and in
  Settings → Athlete model, with Accept and Dismiss; Today may show a one-line card (DESIGN amendment with the app issue).

**ADR-0004 amendment** (it is still Proposed): the ramp result is produced by this executor as P7 (and its peak HR as P1), and
`athlete_confirm_ftp { ride_id }` becomes `athlete_proposal_accept { proposal_id }` with the same guarantees.

#### 2.2.5 Derived baselines (automatic)

Values that set no prescription but feed the coach and the comparisons are recomputed after each analysis, versioned
with `ANALYSIS_VERSION`, shown read-only in Settings → Athlete model ("learned from 14 rides"), and never written to
`athlete_estimate`:

- **HR at power** (`athlete_baseline` rows `hr_at_power`, ONBOARDING `hrAtPower`): over 90 days, mean ± sd HR per 10 W
  band from steady ERG seconds after the first 10 min of a block (09: HR on-kinetics), n per band. Feeds the coach's
  `hr_vs_typical` (ADR-0001) and Review's "your usual HR for that power" (DESIGN §5.5 item 2).
- **Usual HR-recovery τ** (`usual_tau`, #247): median and spread of the last 20 recovery fits (`recovery`).
- **Typical distributions** (`typical_distribution` in `distributions.rs`): the 90-day power and HR histograms.

(Amended, #719: a steady ERG second is a riding second of a version-2 record with a finite target and a counted
compliance class, in a block of constant planned target, from its 601st riding second on, banded by measured power;
version-1 records add none. The usual τ's spread is its interquartile range. The baselines are recomputed once the
executor has nothing runnable left, no ride is loaded and the backfill has drained (a set built halfway through a
version backfill would read only the few re-analysed rides), so a backfill of hundreds of rides recomputes them once,
not per ride. The analysis-derived baselines read one input set: the closed rides of the 90-day window with an `ok`
analysis of the current `ANALYSIS_VERSION`, HR at power those of record version ≥ 2, the typical distributions any.
The usual τ is not analysis-derived and does not read that set: it reads the latest 20 finite, positive fits in
`recovery`. Owing a refresh is held in memory; at start the executor also owes one when the stored baselines are of
another `ANALYSIS_VERSION`, or older than a closed ride's `ok` analysis of this version (every one counts when none is
stored), so an app that quits before a deferred refresh leaves it to the next start (#785).
`crank_domain::analysis` `baseline.rs` holds the rules.)

The rule for this split (owner decision 6): a value the rider would want to veto, because it rescales targets or zones,
is a proposal; a value that only describes the rider's recent rides is a baseline.

#### 2.2.6 Commands

| Command | Does | Refuses |
|---|---|---|
| `ride_analysis(ride_id)` | the stored `RideAnalysis` with its version and status; `pending` while queued | `NotFound` |
| `analysis_rerun(ride_id)` | queues it first | `NotFound`, `Conflict` (the ride is open) |
| `athlete_proposals()` | open proposals | — |
| `athlete_proposal_accept(proposal_id)` | recomputes the values from the proposal's **frozen evidence** and checks that evidence still holds (§2.2.4 "Evidence and acceptance"); writes one estimate per value (two for a CP/W′ pair) with method, ride id, n and the proposal id, in one transaction; marks it accepted. New rides and points ageing out of a window never refuse it | `NotFound`; `Conflict` if the proposal is not `open` (superseded, stale, decided) or its evidence check fails (it is then marked `stale`) |
| `athlete_proposal_dismiss(proposal_id)` | marks it dismissed | `NotFound`; `Conflict` if the proposal is not `open` (superseded, stale, decided) |

#### 2.2.7 Failure handling

- **`failed` is for the ride, not a metric**: only a record that cannot be read (a chunk that does not decode, a
  store error) or a panic fails the ride. It gets `status = failed` and the error text; it is logged at WARN with the ride id and the error kind; the worker moves on. It is retried only by
  a version bump or `analysis_rerun`, never in a loop. Review shows "Analysis failed: …" with Recompute.
- **One metric's trouble never fails the ride.** A metric that is not valid for a ride (no HR, too short, not steady,
  below its coverage minimum of §2.3.1.1) or whose domain function returns an error (`MetricError`, `CompileError`) is
  stored as `invalid { reason }` for **that metric** (an error is also logged at WARN with the metric name), and every
  other metric is analysed. Never 0 or a guess; Review lists only valid metrics (DESIGN §5.5 item 5) and says why the others are missing in *Show as
  table*.
- No `unwrap`; a panic in an analysis is a bug that the blocking task contains (the `JoinError` becomes `failed`).
- Crash during an analysis: the transaction never committed, so the ride has its old rows or none; the next start's
  backfill picks it up.
- (Amended, #719, #784.) An analysis the store refuses deterministically (a constraint violation, a value too big or of
  the wrong type for its column, JSON or input it rejects: `StoreError::is_refusal`, by `SQLITE_*` result code) is
  stored as `failed` with the refusal, so it is not re-run at every start. Any other store error (a full disk, an I/O
  error, a busy or locked database, a store that cannot be written at all) is transient and stores nothing: a ride
  with no analysis stays `pending` until the next start's backfill, and a rerun never overwrites a previous analysis
  with `failed`. (A transient error while *reading* the ride still fails it: #788.) Known limits: the backfill's pause for a loaded ride falls between
  rides (an analysis already running when `ride_load` arrives finishes, a few ms); a ride whose record the core
  could not close in time is not queued at its end, and the next start's backlog (or recovery) picks it up.

### 2.3 Part 3: ride analysis on Review and History

#### 2.3.1 Metric set

##### 2.3.1.1 Seconds, pauses and gaps

The record has one row per **session** second, paused seconds included (`record.rs` `SecondRow`); a value is NaN when
no sample arrived (a dropout, a strap that lost contact, a #610-style speed gap).

- **Riding seconds** are seconds with a riding tick (`workout_s` finite). A paused second has none and is excluded from
  every metric except *duration*.
- **Per-metric valid seconds**: a riding second with a finite value of the metric's own channel (power, HR, cadence,
  speed). A gap in one channel never removes a second from another: an HR loss leaves every power metric intact.
- **No bridging.** A rolling window (NP's 30 s, MMP windows, the 5 s peak HR) never spans a gap or a pause. NP is
  computed per run of consecutive valid power seconds: each run of ≥ 30 s contributes its 30 s windows to one common
  fourth-power mean, `NP = (Σ_runs Σ_windows mean⁴ / total windows)^¼`, which calls the existing `normalized_power` on
  each run (it rejects NaN, `compile.rs` `normalized_power`) and weights each run's fourth-power mean by its window
  count; shorter runs add to average power and work, not to NP. Today's `recorder.rs` `summarize` concatenates the
  power seconds across gaps; issue 6 (§4.1) moves it onto this rule, so the stored summary and the analysis agree.
- **Coverage minimum** (convention): a power metric needs valid power on ≥ 50 % of riding seconds and ≥ 60 s; an HR
  metric ≥ 60 % (decoupling and the LTHR proposals state their own, higher, minimum); a cadence metric ≥ 50 %.
  Below it the metric is `invalid { reason: "power for 0:41 of 1:00:00" }`. Every valid metric carries its coverage, and
  Review shows it when below 100 % (DESIGN §5.5 item 1 already lists gaps per sensor).
- **W′bal across a gap**: the balance is held unchanged through gap seconds (no expenditure, no recovery; convention),
  and the minimum says how many gaps it spans.
- **Speed and distance** (route rides, ADR-0005): distance sums finite speed seconds only, never interpolates, and
  states "excludes 0:12 without speed".
- **Duration** is all recorded seconds (paused included); **riding time** excludes paused seconds; **moving time** is
  riding seconds with power > 0 or cadence > 0.

##### 2.3.1.2 Metrics

"Evidence" means a peer-reviewed study supports the metric's use as stated; "convention" means a coaching or platform
rule. Every metric excludes NaN seconds unless stated; `estimated` seconds count (ADR-0001 §6). All are per ride; set
aggregates are §2.4.4.

| Metric | Formula | Valid when | Class, source |
|---|---|---|---|
| Duration, riding time, moving time | §2.3.1.1 | always | definition |
| Work | Σ P · 1 s / 1000, kJ (exists) | any power | definition |
| kJ/kg | work / snapshot weight | weight set | definition; the durability axis (01) |
| Avg power, NP | mean; NP = (mean of 30 s rolling mean⁴)^¼ (`normalized_power`, exists) | ≥ 30 s power | convention [AC] |
| IF | NP / snapshot FTP | FTP resolved | convention [AC]; FTP ≠ threshold (03) |
| TSS | s × NP × IF / (FTP × 3600) × 100, s = valid power seconds (paused and gap seconds excluded, so a dropout never inflates it) | FTP resolved | convention [AC]; behaves differently at high vs low IF [vanerp2019] (#570 lands this) |
| VI | NP / avg power | ≥ 30 s power | convention [AC] |
| MMP curve | best gap-free mean per duration: 1, 2, 3, 5, 10, 15, 20, 30 s; 1, 2, 3, 4, 5, 6, 8, 10, 12, 15, 20, 30, 40, 50, 60, 75, 90, 120, 150, 180, 240 min (up to the ride's length); each point flagged `self_paced` by the rule of §2.3.2 | the window fits (gap-free, no pause) | definition; its use for CP/W′ is evidence [L22] |
| W′bal min, kJ above CP | `wbal_series` with snapshot CP, W′; Σ max(0, P − CP) | CP, W′ resolved | Skiba model [skiba2012]: evidence B (02); kJ above CP: 01 |
| Power time in zone | Coggan 7 at snapshot FTP (the `compile.rs` bounds), beside the planned `time_in_zone_s` | FTP | convention [AC] |
| HR avg, peak | mean; max 5 s mean | ≥ 60 % HR coverage | definition |
| HR time in zone | Friel 7 (% LTHR) else 5 zones (% HR max), domain tables of #645 | a non-prior reference | convention (DESIGN §18.3 sources) |
| Histograms | power 10 W, HR 5 bpm, cadence 5 rpm (`histogram_from`) | data present | definition |
| Efficiency factor (EF) | NP / avg HR over the steady part | steady part (below) | convention [Fr]; useful only as a trend at matched workouts |
| Aerobic decoupling (Pw:HR) | (EF₁ − EF₂) / EF₁ × 100 over the two halves of the steady part | steady part ≥ 20 min after the first 10 min, VI ≤ 1.05 on it, ≥ 90 % HR coverage | drift as a durability marker: evidence B/C [rothschild2025, stevenson2022] (09); cut-offs: none, **no verdict shown** (owner decision 13) |
| Cadence avg, distribution, drift | mean over pedalling seconds; histogram; 2nd vs 1st half of steady blocks, rpm | cadence present | 08: drift tracks fatigue, evidence C [barsumyan2026] |
| On target (compliance) | share of counted ERG seconds within ±5 % of the controlled target, settling excluded, per block and ride | recorded target (§2.3.2) | the one definition, DESIGN §5.5 / ADR-0002 §7.8 |
| Durability | MMP 1, 5, 20 min after 10/20/30 kJ/kg, as % of the ride's own fresh MMP | weight set, the ride crosses the checkpoint and has ≥ the duration after it; shown for self-paced points only | field durability repeatable: evidence B [mateomarch2025reliability]; checkpoints from 01 |
| HR recoveries | τ ± fit uncertainty against usual τ (exists, DESIGN §5.5 item 4) | recovery blocks | as DESIGN |
| Ride category | the **highest** zone (Coggan 7, at snapshot FTP) holding ≥ 25 % of the work-phase seconds (all riding seconds when the ride has no work phase: free and route rides), mapped to recovery (Z1), endurance (Z2), tempo (Z3), threshold (Z4), VO2 (Z5), anaerobic (Z6–7); `test` for an assessment. Free and route rides get a category too; their kind is a separate filter (§2.4.3) | valid power | convention (this ADR). "Highest zone over a share" rather than "most seconds", so a 5 × 3 min VO2 session is VO2 even with long recoveries, and an over-under set is not filed under its lower zone. Known weakness: a short hard block inside a long ride (under 25 % of it) leaves the ride "endurance", and the 25 % is arbitrary; the category is a filter aid, never a load measure |

**Trends** (set level, §2.4.4): weekly hours, kJ, TSS; time in 3 zones (06; the polarization index is evidence C
[treff2019] and is shown with its formula); CTL/ATL/TSB as exponentially weighted daily TSS with 42- and 7-day
constants: `CTL_d = CTL_{d−1} + (TSS_d − CTL_{d−1}) · (1 − e^(−1/42))` (ATL the same with 7), TSB_d = CTL_{d−1} −
ATL_{d−1}. The exact decay `1 − e^(−1/τ)` is used rather than the common `1/τ` approximation (they differ by ~1 % at
τ = 42: 0.0235 vs 0.0238), so other tools' numbers will not match to the unit. Both start at 0 on the day of the first
ride (or the first imported day) and the first 42 days are drawn "building"; a day's TSS is the sum of its rides'
TSS; a ride without TSS (no FTP) adds 0 and the chart says "n rides without TSS". Labelled "descriptive trend (model with generic constants)" (13: fitness–fatigue models fit history but
predict an individual poorly [busso2023]; generic constants are not appropriate for individuals [vermeire2022]).

**Not in this ADR**: DFA-α1 on Review (the domain has it; it needs the RR record and the guard rules of 04), OmPD,
Pmax fit, AEPF/CPV/torque, stamina and fuel (#18), HR reserve zones.

#### 2.3.2 Recording what compliance and comparison need

The record gains five per-second metrics in `record.rs` `METRICS` (no schema change: `ride_chunk.metric` is text),
and the ride an end cause (§2.5):

- `target_w`: the controlled target at the last riding tick of the second (after easing, ± and coach changes, the
  target the rider was given); NaN outside ERG. It is the target compliance compares with (ADR-0002 §7.8): during a
  soft start or a release it is the block's target, not the ramp step or the 0 % resistance, and a paused second
  without a riding tick has none. (Amended, #717: when the eased ERG target of #693/#712 lands, `target_w` stays the
  §7.8 target, the plan line with ± and coach changes applied; the ticks on which the commanded target is off that
  line are §7.10.5 settle, class 4, so the record needs no change.)
- `compliance`: the second's class, one value per cause, so stored data can separate them (the live
  `StreamCompliance` counts are sums of these classes: `within_s` = 1, `counted_s` = 1 + 2 + 3, `excluded_s` = 4–9;
  class 0 is in none of them, amended in #717: before it a second without an ERG target counted as excluded):

  | Class | Meaning |
  |---|---|
  | 0 | no ERG target this second (NaN `target_w`): a free, SIM or resistance block, a ride without blocks |
  | 1 | counted, within ±5 % of the target |
  | 2 | counted, below −5 % |
  | 3 | counted, above +5 % |
  | 4 | excluded: settling after a target change (ADR-0002 §7.8); amended, #717: also an ERG tick on which the engine could send no control (the link not ready, or the previous ride's end mode still owed, #279), which keeps the block's `target_w`, since the target has not been applied, so an ERG second is never read as a free one |
  | 5 | excluded: ERG released for low cadence (§7.4), until its re-engage settles |
  | 6 | excluded: paused by the rider (or by the engine on a trainer loss) |
  | 7 | excluded: trainer verdict `suspect` (ADR-0002 A5) |
  | 8 | excluded: trainer verdict `not_following` (ADR-0002 A3) |
  | 9 | excluded: no 3 s power (amended, #717): an ERG second nothing above excludes, with no power sample in the last 3 s (page 25 keeps arriving with an invalid power field, so the ride is not paused for a loss); there is nothing to compare with the target. P10 and P11 treat it like every other excluded class (a block with such a second is a block with a dropout) |

  When several excluded causes hold in one second, the precedence is 6, 8, 7, 5, 4 (pause and trainer verdicts
  first), so a release during a trainer fault is recorded as the fault; class 9 applies only when none of them holds,
  and a paused second is 6 also in a free block. A second's class is the highest-precedence cause among its four
  ticks (6, 8, 7, 5, 4, then 0); only a second with none of them is judged by its 3 s power (1, 2, 3 or 9) against the
  target of its last tick. Class 5 runs from the release until the soft start after its re-engage is over and its
  settle has run out (§7.4, §7.5, §7.8 c); a re-engage completed outside ERG (in a free block or a pause) ends it
  there, and the soft start owed for leaving ERG is class 4.
- `adj_rider_pct` and `adj_coach_pct`: the rider's (±) and the coach's cumulative adjustment of the target at that
  second, in percent of the planned target (0 when none; the given target is the planned one with both applied, as
  ADR-0002 §7 composes them). The source of a change is known to the engine when it applies it; recording it is
  what lets P10 tell a rider's − from a coach's easing. (Amended, #717: the engine has neither a rider ± nor a coach
  change yet, so both are written as 0, which is what holds without one; the rider ± command (#761) and the coach's
  changes (#248) start writing them. #761 has landed: `adj_rider_pct` is the rider's offset in force at the second's
  last tick, a multiple of 5 from −50 to +25, on every second of the ride, paused and free ones included; `target_w`
  is the target with it applied.)
- `block_end`: NaN except on a block's last riding second, where it says how the block ended, from the engine's
  `lap.rs` `LapEnd` plus the live edit: 1 completed (its time ran out), 2 skipped by the rider, 3 stopped (the ride
  ended during it), 4 ended by a live end-set edit (DESIGN §17). (Amended, #717: 4 is not written until the engine
  has live edits, #240; a ride without blocks, a free ride, has no block ends; the paused seconds after a block's last
  riding second are no block's. The engine appends every second at once, with `block_end` NaN, and when a block ends
  (the next block's first tick, a skip, the ride's end) sets it on that block's last riding second
  (`RideRecorder::set_block_end`, `Store::amend_second`, which rewrites the value in the buffered minute or in the
  stored chunk and commits at once). A crash loses what it always did, the seconds after the last 5 s flush; a block
  whose end was not yet set when the crash came has no `block_end`, as a ride closed by recovery has no ending block.)

**Ride end cause.** `ride.state` cannot tell a rider's End from other ends: `finished` covers both the rider's End and
the workout running out, and `aborted` covers crash recovery and the core's forced end (`dto.rs` `RideOutcome`,
`RideEnding`). Migration 0005 adds `ride.end_cause`, written by the core when the ride is closed: `completed` (the
workout ran out), `rider_end` (End), `safety` (Report symptom or a medical stop, DESIGN §5.2), `forced` (#331),
`recovered` (closed by crash recovery); NULL for older rides. (Amended, #717: skipping the last block runs the workout
out, `completed`; quitting the app ends the ride as the rider's End, `rider_end`; `forced` is written by the store's
`abort_ride`, `recovered` by its recovery at open. No core path writes `safety` yet: the in-ride symptom report and
medical stop are #762.)

The executor's per-interval stats come from one pure domain function over the record, segmented by the recorded
`block` and the workout's node path and iteration, and are written to `lap`. The engine's live lap stats (#12) must
equal that function on the same seconds: a test feeds the engine's per-second rows to the domain function and compares
it with the engine's lap output (one definition, as the following-model fixture ties the engine to its model). Rides
recorded before this change have no `target_w`: their on-target is `invalid { reason: "not recorded" }`.

**Record version and `self_paced`.** A NaN `target_w` must not be read as "outside ERG" on a ride that never recorded
the target. So `ride.record_version` (migration 0005: `INTEGER NOT NULL DEFAULT 1`, every existing ride is 1) says
which metrics the record holds; the recorder writes **2** from the change that adds `target_w`, `compliance`,
`adj_rider_pct`, `adj_coach_pct` and `block_end` (all five together), and any later record change bumps it again.
P10 and P11 count only rides with `record_version` ≥ 2. A second is self-paced when:

- **record version ≥ 2**: it is a riding second and its `target_w` is NaN (no ERG target: free ride, resistance, SIM,
  a self-paced test, the ADR-0004 cool-down);
- **record version 1**: only when the ride's `kind` is `free` or `route` (no ERG anywhere in the ride). Every other
  version-1 ride, ERG workouts and their free blocks included, has **no** self-paced seconds, because the record
  cannot tell its blocks apart. Its MMP is stored and shown, flagged `self_paced = false`, and never feeds a fit,
  a durability figure or a proposal.

A version-1 ride never becomes version 2 by re-analysis; the record is what it is.

#### 2.3.3 Review and History

- **Review §5.5 item 5 "All numbers"** and **item 6 "Analytics"** (#108) read `ride_analysis(ride_id)`: the table of
  §2.3.1 (valid metrics only, each with its unit and, on hover/focus, its definition), time at power, the PD curve
  with the 90-day envelope and the CP model drawn (± band), HR time in zone, cadence distribution, durability when
  valid. Every chart has *Show as table* and keyboard inspection (#71).
- **Stored traces**: Review of any past ride draws its traces from the record through `ride_series` (§2.4.2), so the
  "a ride opened from the list shows its figures only" limit of DESIGN §5.5 ends.
- **Proposals** for the ride sit under the intent verdict (§2.2.4).
- **History §5.6**: the athlete model card reads `athlete_model()`; the CP trend reads accepted `cp` estimates; the PD
  curve reads `ride_mmp` (latest ride / 90 days / all time). The rides table gains TSS and category columns.
- FIT export (#257) reads the record, not the analysis; unchanged.

### 2.4 Part 4: comparison and statistics over a set of rides

#### 2.4.1 Two rides, and one workout across dates

- **Same workout across dates**: rides whose snapshot `workout_json` has the same workout id. Intervals align by
  (node id, iteration) when both rides have it; when node ids differ (an edited workout) and the compiled block lists
  have the same shape (same count, phases and durations), by block index; otherwise only whole-ride figures compare,
  and the view says why.
- **Per-interval table** (up to the 10 latest rides of the workout as columns, newest first): avg power, on target,
  avg HR, HR per watt, cadence, decoupling where valid, RPE (#106) when rated; each cell with its delta to the previous
  ride of the workout.
- **Overlay of two rides** (A and B): power and HR panels on one x axis of **workout time** (`workout_s`, so a pause
  does not shift the blocks), A solid, B dashed, each with its word; gaps never bridged (DESIGN §18.7 rule 17).
- **Any two rides**: MMP curves overlaid, zone distributions side by side (power and, when both have it, HR),
  the scalar table with deltas.

#### 2.4.2 Series for overlays

`ride_series(ride_id, metrics, axis: session | workout, from_s, to_s, max_points)` returns per bucket the min, max
and mean of each metric (≤ 2 000 buckets; one per second when the span is shorter), computed in the core from the
chunks. It is the same downsampling rule as #599's live trace (min/max per pixel column), so a stored ride and the
live ride draw the same vertices; #599's acceptance test (vertices equal the full series at one per second) is reused.

**Buckets and gaps** (amended in #721, architect ruling 2026-12-30). The span `from_s..to_s` (whole seconds; `to_s`
omitted is the end of the record on the axis) is cut into fixed buckets of `⌈(to_s − from_s) / max_points⌉` s, the
last ending at `to_s`; `max_points` is 1 to 2 000. A second belongs to the bucket in which it ends (session second `s`
ends at `s + 1`; on the workout axis, at its recorded `workout_s`; a paused second has no workout position and is in no
bucket). Each bucket carries the min, max and mean of its seconds **that have data** (the mean over them, never over
the bucket's width), `n`, the count of those seconds (the weight of the mean), and `missing`, the count of its seconds
**without data** for that metric; a bucket with no data is `null`. Nothing is interpolated. A second without data
still has its position (session second `s`, or its recorded `workout_s`) and is counted in its bucket's `missing`.
**On both axes a bucket is a gap iff it is `null` or its `missing` is above 0**, and the consumer breaks the line
there, so a gap stays a gap at any zoom (DESIGN §18.7 rule 17). No comparison with the bucket's width is made: on
**workout time** (`workout_s`, riding ticks / 4) a second cut by a pause or a resume ends on a fractional position, so
two seconds can end in one 1 s bucket, and a bucket with a dropped second can still hold its width of seconds with
data. A paused second has no workout position: on workout time it is in no bucket and counted nowhere (a pause takes
no room); on session time it is counted like any second, so a pause is a gap there. **Every second is in the record:**
the engine's clock ticks through a dropout and a trainer loss (a trainer loss is a pause), the recorder appends every
session second (`crank_engine::RideRecorder::append_second`, consecutive from 0), and the store refuses a second that is
not the next one, so a second without data is a row without values, never a missing row; seconds past the record's
end are not seconds of the ride and count nowhere (architect ruling, #721 review round 5, 2026-12-31: it replaces the
`n` below the width rule, which missed the dropout of a full workout-time bucket). A skip does not move `workout_s` (it keeps counting), so on workout time
the blocks after a skip sit earlier than planned; a pause takes no room (amended in #721 review, 2026-12-31). The rule is one pure function,
`crank_domain::series::downsample`, which #599's backfill reuses. Rejected:

- *a new bucket at every gap*, so no bucket spans one: exact, but the count is no longer bounded by 2 000 (a strap
  dropping every other second doubles it) and would need a second bound;
- *a fixed bucket that is `null` when any of its seconds lacks data*: bounded and simple, but one dropped second
  blanks a whole bucket, ~11 s of a 6 h ride.

**Metrics.** `power`, `cadence`, `speed`, `hr`, `target_w`, `adj_rider_pct` and `adj_coach_pct`. The coded metrics
(`compliance`, `block_end`, `block`), whose min and mean mean nothing, and `workout_s`, the workout axis, are refused
with `InvalidInput` naming the metric. A version-2 metric of a version-1 ride (§2.3.2) is not an error: its series is
`null` with the reason `not_recorded`. An unknown ride is `NotFound`; a store failure or a record the decoder refuses
is `Storage`.

#### 2.4.3 Choosing the set

```rust
pub struct RideFilter {
    pub from: Option<LocalDate>,          // inclusive, the rider's local calendar
    pub to: Option<LocalDate>,
    pub workout_ids: Vec<String>,         // empty = any
    pub categories: Vec<RideCategory>,    // empty = any (§2.3.1)
    pub kinds: Vec<RideKind>,             // workout | free | assessment | route
    pub include_aborted: bool,            // default false
    pub ride_ids: Option<Vec<String>>,    // an explicit selection; the other fields are ignored when set
}
```

**Tags.** Workouts and rides have no tags today. v1 filters by the derived category (owner decision 14); rider-defined
tags are their own issue (filed on acceptance), and when they land they become one more `RideFilter` field.

**In the UI** (History, DESIGN amendment with the app issue):

- a **filter bar** above the rides table: date range presets (7 days, 28 days, 90 days, 365 days, all, custom),
  a workout picker, category chips, kind chips, "include ended early"; 32 px controls (§18.4). The filter stays while
  History is the view, as "Last opened" does (DESIGN §5.6);
- a **tick column** in the rides table; ticking rides switches the stats panel to "Selected (n)" and back with
  "Clear selection";
- **Compare** is enabled with exactly two ticked rides and opens the Compare view (`history/compare?a=…&b=…`), with
  the way back to History;
- **Review → "Other rides of this workout"** opens History filtered to that workout, and **"Compare with the previous
  ride"** opens Compare with the two.

#### 2.4.4 Statistics over the set

`rides_stats(filter) -> SetStats`, computed in the core by SQL over the derived tables of §2.2.3 (never by decoding
chunks):

- **Totals**: rides, duration, moving time, work, TSS (rides without FTP are counted and named "n without TSS").
- **Zone time**: the sum per scheme and zone. Each ride's zone time used its own snapshot, so the sum is "time in your
  zones as they were then", and the panel says so.
- **Distributions**: the sum of `ride_hist` per bin (fixed bins make this exact).
- **MMP envelope**: max per duration, with the ride and date of each best; the CP model fitted to the set's
  self-paced points when the §2.2.4 conditions hold (shown, never proposed: proposals come from rides).
- **Weekly series**: hours, kJ, TSS, zone time per ISO week.
- **Trend of a chosen metric**: one point per ride of any `ride_metric` (EF, decoupling, NP, avg HR, on target, …),
  with a 28-day rolling median line.
- **Load trend** (CTL/ATL/TSB) is always computed over **all** rides, because a filtered load is meaningless; the
  filter only marks which rides are in the set.

Performance: per ride, `ride_mmp` ~35 rows, `ride_zone_time` ≤ 19, `ride_hist` ≤ ~120, `ride_metric` ~30. Five years
of daily rides is ~2 000 rides and ~400 000 narrow rows; the aggregates are indexed `GROUP BY` queries. A 6 h ride's
analysis decodes 21 600 seconds × 8 metrics (~0.7 MB of `f32`) once; MMP over 35 durations uses prefix sums, O(n · d).

### 2.5 Data model and migrations

Two migrations, each with the part that needs it:

**`0005_athlete_model.sql`** (Part 1):

- Rebuild `athlete_estimate` (no row has ever been written by code, §1.1) with `id INTEGER PRIMARY KEY` (a rowid alias
  survives `VACUUM`), `kind TEXT NOT NULL CHECK (kind IN ('estimate','cleared'))`, `method TEXT` (amended, #739:
  NULL exactly for a `cleared` row, which has no value, sd, source, method or n either; a kind CHECK enforces both
  shapes), `ride_id TEXT REFERENCES ride(id) ON DELETE SET NULL`, `proposal_id INTEGER REFERENCES
  athlete_proposal(id) ON DELETE SET NULL` (the accepted proposal that wrote it), `param` checked
  against the eight names, `source` against the five; copy any existing rows (method `legacy`); keep the
  `(param, updated_at DESC)` index.
- **The migration never aborts on a legacy row** (#739: a failed migration fails every launch, so the app never
  opens). A legacy `athlete_estimate` row whose `param` is not one of the eight, whose `source` is not one of the
  five, or whose numbers would not decode (value or sd not a number, `n` not a non-negative integer, `updated_at`
  not an integer) is **skipped**, not mapped: there is no rule that would map an unknown name or source to a known
  one, and no code ever wrote such a row (§1.1). It is kept verbatim in `athlete_estimate_skipped (id, from_table,
  from_rowid, param, value, sd, source, n, updated_at, reason)`, untyped, with `reason` `param`, `source` or
  `number` (the first that applies); that table is the migration's log, and nothing reads or writes it after 0005.
- Copy a numeric `athlete_profile.weight` into `athlete_estimate` (`weight`, `self_report`, method `profile`; a weight
  that is not a number is skipped into `athlete_estimate_skipped`, reason `number`) and drop
  the column (`ALTER TABLE … DROP COLUMN`, SQLite ≥ 3.35, guaranteed by the bundled `rusqlite`).
- `ALTER TABLE ride ADD COLUMN athlete_json TEXT` (the snapshot; NULL for older rides) and
  `ADD COLUMN kind TEXT CHECK (kind IN ('workout','free','assessment','route'))`, back-filled from what each row
  holds (`route_json` → route; the free-ride workout id `free-ride`, as `core.rs` maps it to a `null` `workout_id` → free;
  else workout; a `workout_json` that is not valid JSON is read as a workout, never passed to `json_extract`, which
  raises on it, #739). ADR-0004's `RideKind` writes it.
- `ALTER TABLE checkin ADD COLUMN unwell INTEGER CHECK (unwell IN (0, 1))`. Today nothing stores the "Unwell today"
  answer: DESIGN §5.8 makes it a day state that resets the next day, and `checkin` has no column for it. P10 and P11
  need it after the ride, so the daily check-in (#94, the Today check-in) writes it on the check-in row of that day;
  the executor reads the rider's local date of `checkin.at` and of `ride.started_at`. `checkin` can hold several rows on
  one day (`0001_initial.sql`, keyed by `id`): the day is unwell if **any** of its rows has `unwell = 1`, so a later
  "no" the same day does not clear it. A day with no check-in row is not unwell (the guard of #81 only refuses rides
  on a day answered yes).
- `ALTER TABLE ride ADD COLUMN end_cause TEXT CHECK (end_cause IN ('completed','rider_end','safety','forced',
  'recovered'))` (§2.3.2 "Ride end cause"); NULL for older rides.
- `ALTER TABLE ride ADD COLUMN record_version INTEGER NOT NULL DEFAULT 1` (§2.3.2): every existing ride is
  version 1; the recorder keeps writing 1 until issue 5 makes it 2.
- `athlete_proposal (id INTEGER PRIMARY KEY, ride_id TEXT NOT NULL REFERENCES ride(id) ON DELETE CASCADE, method TEXT
  NOT NULL, generation INTEGER NOT NULL, values_json TEXT NOT NULL` (one or two `{param, value, sd}`: CP and W′ for P5
  and P6, one param otherwise), `evidence_json TEXT NOT NULL, analysis_version INTEGER NOT NULL, status CHECK (status IN
  ('open','accepted','dismissed','superseded','stale')), stale_reason CHECK (stale_reason IN ('version','ride_deleted',
  'cp_replaced','displaced')), created_at, decided_at, UNIQUE (ride_id, method, generation))`, plus
  `athlete_proposal_param (proposal_id REFERENCES athlete_proposal(id) ON DELETE CASCADE, param, PRIMARY KEY
  (proposal_id, param))` so "open proposals touching param X" is an indexed query. The raise rules of §2.2.4 "Never raised
  twice" sit in the core, not in a constraint.

**`0006_ride_analysis.sql`** (Part 2): `ride_analysis`, `ride_metric`, `ride_mmp`, `ride_zone_time`, `ride_hist`,
`athlete_baseline (kind, key, value_json, version, computed_at, PRIMARY KEY (kind, key))`, each with
`REFERENCES ride(id)` where keyed by ride, and indexes for the set queries (`ride_metric(metric)`,
`ride_mmp(duration_s)`).

Derived tables are rebuildable from `ride` + `ride_chunk`; a store check (#166's schema check) may drop and rebuild
them, never the record or `athlete_estimate`.

### 2.6 Privacy

Everything is computed and stored on the machine. No new network access. The analysis tables are part of `crank.db`
and are exported only where rides already leave by the rider's choice (FIT export #257, intervals.icu). Logs carry ride
ids and error kinds, never metric values. What a workout-generation provider may receive is #699's decision; §2.7 lists
what this ADR makes available, not what is sent.

### 2.7 What generation (#699) and the coach (ADR-0001) consume

- **`training_context(now) -> TrainingContext`** (core, read-only, one DTO): the current snapshot (with sd and age),
  the last 7/28/42-day hours, kJ, TSS and time in 3 zones, CTL/ATL/TSB (labelled descriptive), days since the last
  ride per category, the last 10 rides' RPE, completion (outcome) and on target. #699's built-in rules and every
  provider read only this; a user endpoint gets whatever subset #699's ADR allows.
- **The coach (in-ride judge)** reads the loaded ride's snapshot (CP, W′, HR max, LTHR, #247) and the baselines of
  §2.2.5 (HR at power for `hr_vs_typical`, usual τ). It never reads a proposal.
- **Uncertainty reaches both**: a high FTP sd moves targets to the conservative side (ONBOARDING §4); the context
  carries the sd, and #699 decides how its generator uses it.

### 2.8 Tests

- **Domain (pure)**: each §2.3.1 metric against hand-made records (constant power, a step, gaps at window edges,
  `estimated` seconds); MMP equals a brute-force O(n²) reference on random records (property test); NP and the
  compiled TSS agree on a ride that rides the plan exactly; the CP OLS fit recovers CP and W′ from points generated
  by the model with noise, refuses two points and refuses a span below 2–10 min; each validity rule on its own;
  priors and bounds; the golden fixture pins `ANALYSIS_VERSION` (§2.2.2).
- **Gaps and pauses (§2.3.1.1)**, each a domain test: a 10 s power dropout in the middle of a 30 s NP window (NP equals
  the run-wise reference, never the concatenated trace, and the ride is not `failed`); a 20 s run between two gaps
  (counts for average power and work, not NP); power below the coverage minimum (power metrics `invalid`, HR metrics
  still valid); an HR loss for half the ride (HR metrics `invalid` or valid by coverage, every power metric unchanged);
  #610-style speed gaps (distance excludes them, nothing interpolated, nothing else affected); a ride with no power at
  all; paused seconds (in duration only; TSS's s and every window exclude them); W′bal held across a gap; a metric
  whose domain function returns an error is `invalid` while the rest is stored (`ok`).
- **Self-paced rule (§2.3.2)**: a version-1 ERG ride flags no MMP point self-paced; a version-1 free ride flags all;
  a version-2 ride flags exactly its NaN-target riding seconds.
- **Engine/domain tie**: the live lap stats equal the domain interval function on the same seconds (§2.3.2).
- **Store**: migrations 0005 and 0006 on a v4 database with rows (weight copied, kinds back-filled, estimates kept);
  the derived rows of one ride are replaced atomically; `EstimateOrigin` is the only way to append an estimate.
- **Core**: the executor runs on ride end, on rerun, and on backfill (version bump re-runs; a failed ride is not
  retried in a loop; backfill pauses while a ride is loaded); proposals P1–P11 fire and do not fire at their edges, never
  write an estimate, respect "newer only" and supersede; a P6 proposal is still acceptable after new rides arrive and
  after its oldest point leaves the 90-day window (accept uses the frozen evidence); it becomes `stale` (`Conflict` on
  accept) after a version bump and after one of its evidence rides is deleted, **at the same analysis version**, and
  the re-evaluation raises generation 2; a P8 proposal becomes `stale` (`cp_replaced`) when CP is accepted, set,
  reverted or cleared; deleting fit ride B marks an `open` proposal of ride A that used it `stale`, while A's
  `dismissed` proposal stays `dismissed` (not re-raised) and A's `accepted` one stays `accepted` with its estimate's
  `proposal_id` intact; deleting a proposal's triggering ride deletes its rows and leaves an accepted estimate with
  NULL `ride_id`/`proposal_id`; a CP/W′ pair is accepted as two estimates in one transaction and a manual W′
  supersedes it; `athlete_set`, `athlete_revert` and `athlete_clear` supersede the parameter's open proposals; a
  superseded, accepted or dismissed proposal is not raised again; accept refuses stale,
  superseded and decided proposals; downward FTP: P7 proposes a ramp result below the current FTP; P9 fires on a CP
  assessment below FTP and never on a ride-based fit; P10 fires on its 3rd qualifying ride within 28 days and not on
  the 2nd, not on a block with a dropout, pause, suspect or trainer-not-following second, not on a block whose
  only misses are §7.4 releases with their re-engage (a release that drops counted seconds below 80 % makes the block
  no evidence), not on an unwell day, not when the misses are above the target, not on a block the rider raised with
  +, and it counts a rider's −5 % as failed while a coach's easing is measured against the eased target; a block with
  < 80 % counted seconds or ridden < 80 % of its plan (not ended by the rider) is no evidence; it caps at −10 %; P11
  fires on 4 rides whose first and last are 14 days apart and not on 4 rides within 13 days, ignores one hot day,
  compares against the baseline of the 90 days before the first counted ride, and skips a block whose band has < 20
  min from < 3 rides; a block with `adj_rider_pct` = −3 counts for P10 but not for P11; a coach easing halfway
  through a P10 block gives a ratio against the time-weighted mean of the two reference targets; a dismissed P10 is not raised again on the next ride, only after 3 new qualifying rides after
  the dismissal; P9 from a 240 W CP test against FTP 255 W is open, then a 260 W P6 CP is accepted: P9 goes `stale`
  (`cp_replaced`), accept refuses it with `Conflict`, and re-evaluation against CP 260 W raises no downward proposal;
  with P10 open, a ramp test's P7 displaces it (`displaced`) and, after P7 is dismissed, re-evaluation raises P10's
  next generation if it still fires; a P8 that would fire while a P10 is open (both ride-based) is raised only if its
  triggering ride is newer; a downward P7 or P9 offers no test while P10 and P11 offer
  the ramp test; three rides whose threshold blocks the rider lowered by 10 % with − and then held give a P10 at
  ≈ FTP × 0.90 (reference target, not the lowered one); three rides whose blocks were ended early by the rider at full
  power compute a value ≥ FTP and raise nothing; a rider − of 3 % is ordinary evidence, judged against the lowered
  target; class-0 seconds in an ERG block count as excluded; a ride whose `end_cause` is `safety` is not counted, and
  a block stopped by a `forced` end is no evidence; a version-1 ride is never counted; a day with a "no" and a later
  "yes" unwell row is unwell; a 90-day history with no hard efforts raises no downward proposal; rides before FTP's
  `updated_at` are not counted; a ramp test's P7 displaces an open P10 or P11;
  the snapshot is frozen at load (a Settings change mid-ride does not reach the ride); IF/TSS use the
  snapshot; a model change re-analyses nothing.
- **App**: each mock backend models every refusal of the commands it calls (repo convention, with the core
  `file.rs symbol`); Settings → Athlete model edit, revert, clear, proposals; History filter, selection, Compare;
  design-harness fixtures for each new screen state at both viewports and themes.

## 3. Alternatives considered

- **Write analysis results straight into the model** (the "Bayesian-style updating" of ONBOARDING §3 taken literally).
  Rejected: a strap spike or an ERG-limited curve would silently rescale every workout and zone; ADR-0004 already chose
  the confirm for the same reason. Baselines that set nothing do update automatically (§2.2.5).
- **Recompute IF/TSS of old rides with today's FTP.** Rejected: history would change every time FTP changes, and a
  ride's IF would no longer describe what the rider was asked to do. The ride's snapshot is the truth; the stats panel
  can still show today's zones on a set when a later issue asks for it.
- **Compute analysis on the fly on every Review open, store nothing.** Rejected: set statistics over hundreds of rides
  would decode every chunk on each query, and proposals need a stable key to be accepted against.
- **Store analysis only as JSON per ride.** Rejected for sets: SUM/MAX across rides then needs JSON parsing in SQL or
  in Rust over every ride; the narrow tables are projections of the same JSON (§2.2.3).
- **A separate analysis process or crate.** Rejected: it would need the lock rules of a second writer; the core
  already owns the store writer, and the pure part lives in `crank-domain` like every other metric.
- **Fit CP with a nonlinear optimiser now.** Rejected for v1: the linear `1/t` form of the 2-parameter model has a
  closed form and standard errors; the OmPD fit (#18) is where a library earns its place.
- **Include ERG seconds in the CP fit.** Rejected: an ERG effort is the target, not the rider's maximum; the envelope
  at those durations would bias CP low (01 "only update from blocks flagged maximal/self-paced").
- **Rider tags first.** Deferred, not rejected: derived categories cost nothing and need no curation; tags need a
  workout and ride editing surface (filed on acceptance).
- **Show a decoupling verdict (< 5 % "aerobic base OK").** Rejected: grade D, no supporting study (09).
- **Time-decay the stored value** (half-life 6 weeks). Rejected for v1: it changes targets without an event the rider
  can see. Staleness is shown; the fit window carries recency.

## 4. Consequences

- A rider can set FTP, HR references and weight today, and every workout, zone and ride reads them; the 250 W constant
  and the hidden CP/W′ go.
- Every ride carries the model it was ridden with; history is stable under model changes.
- The executor gives Review its full numbers, History its trends and the coach its baselines, from one versioned pure
  function.
- Proposals put the rider in the loop for every change that rescales targets.
- Comparison and set statistics are SQL over small derived tables, cheap at any history length.
- The record grows by five metrics (~20 bytes per second as `f32`); a 3 h ride grows by ~216 kB.
- Harder: every metric change needs a version bump and a fixture regeneration (intended).
- ADR-0004 needs the small amendment of §2.2.4 before its core issue is implemented.

### 4.1 Implementation issues, in order (listed here, filed on acceptance)

**Part 1: athlete model**

1. domain: `athlete` module: `AthleteParam`, `Estimate`, `Source`, bounds, priors (§2.1.1–§2.1.2), `AthleteSnapshot`
   and resolution; HR-zone tables to the domain (#645) alongside.
2. store: migration 0005 (§2.5) and the estimate/proposal API with `EstimateOrigin`.
3. core: `athlete_model`, `athlete_set`, `athlete_history`, `athlete_revert`, `athlete_clear`; the snapshot at
   `ride_load` and in `ride.athlete_json`; FTP from the snapshot into `compile_workout` (removes `FTP_W`); #247 resolves
   from the same snapshot; bindings.
4. app: Settings → Athlete model (#113) and the read that replaces `athleteHr.ts`; DESIGN §5.9 amendment.

**Part 2: executor**

5. engine + store + core: record `target_w`, `compliance`, the adjustment metrics and `block_end` per second, write
   `ride.end_cause`, and write `record_version = 2` (§2.3.2; the
   column comes with migration 0005), with the engine/domain lap tie test.
6. domain: `analysis` module, metrics of §2.3.1 with the gap rules of §2.3.1.1 (run-wise NP; `recorder.rs`
   `summarize` moves onto it), intervals, the self-paced rule, `ANALYSIS_VERSION`, golden fixture.
7. store + core: migration 0006, the executor (triggers, backfill, failure handling), `lap` rows, `ride_analysis`,
   `analysis_rerun`, baselines (§2.2.5).
8. domain + core: proposals P1, P2, P4, P6, P7, P8, P10, P11, the CP fit, frozen evidence and accept against it,
   `athlete_proposals`, accept and dismiss, manual entry superseding; the ADR-0004 amendment applied. P3 (LTHR from a
   30-min effort, the ride-segment form) lands here; its test form, P5 and P9 land with the self-paced test ADR.

**Part 3: ride analysis**

9. core: `ride_series` (§2.4.2; shares #599's downsampling).
10. app: Review All numbers and Analytics (#108), stored traces, proposals on Review; History athlete card, CP trend,
    PD curve, TSS and category columns (#109); DESIGN §5.5/§5.6 amendment.

**Part 4: comparison and sets**

11. core: `RideFilter`, `rides_stats`, same-workout interval alignment and the comparison DTOs.
12. app: History filter bar, tick column, stats panel, Compare view, Review links; DESIGN amendment.
13. core: `training_context` for #699 and the planner.

Follow-ups filed on acceptance: rider tags (§2.4.3); OmPD and Pmax fit, with the optimiser library search (into #18).

## 5. Open questions

| Question | Recommendation | Issue | Milestone |
|---|---|---|---|
| The 19 decisions of "For the owner" | as written | filed on acceptance | — |
| Should a prior HR max ever drive HR zones (with a "calibrating" badge) instead of showing none? | no (decision 5) | filed on acceptance | — |
| Should CP/W′ estimates widen their sd with age instead of only being marked stale? | not in v1 | filed on acceptance | — |
| The LTHR test ride (30-min self-paced effort) and the CP assessment: protocol, UI and safety | their own ADR after ADR-0004 (owner: CP assessment next); this ADR only defines where their results land (P3, P5) | filed on acceptance | — |

## 6. References (checked 2026-11-22)

- [AC] Allen H, Coggan A, McGregor S. *Training and Racing with a Power Meter*, 3rd ed., VeloPress, 2019: NP, IF, TSS,
  VI, the 7 power zones (definitions; convention).
- [Fr] Friel J. *The Cyclist's Training Bible*, 5th ed., VeloPress, 2018: efficiency factor and Pw:HR decoupling
  (convention).
- [T01] Tanaka H, Monahan KD, Seals DR (2001). Age-predicted maximal heart rate revisited. *J Am Coll Cardiol*
  37(1):153–156, doi:10.1016/S0735-1097(00)01054-8.
- [AHA] American Heart Association, "All About Heart Rate (Pulse)", heart.org (checked 2026-12-14): "A normal resting
  heart rate is between 60 and 100 beats per minute".
- [K21] Karsten et al. (2021), *Front Physiol* 11:613151 (as ADR-0004).
- [L22] Leo et al. (2022), *Eur J Appl Physiol* 122(2):301–316 (as ADR-0004).
- Knowledge pack (`spec/knowledge-pack/references.bib`): [leo2021], [skiba2012], [vanerp2019], [busso2023],
  [vermeire2022], [treff2019], [lamberts2009], [rothschild2025], [stevenson2022], [barsumyan2026], [mateomarch2025reliability];
  files 01, 02, 03, 06, 08, 09, 13.
- In repo: `spec/ONBOARDING.md` §2–§5; DESIGN §5.5, §5.6, §5.9, §18.3, §18.4, §18.7; ADR-0001 §4.3.10, §6, §9.4;
  ADR-0002 §7.8; ADR-0004 (branch `docs/486-threshold-test-decision`); `crates/crank-store/migrations/0001_initial.sql`,
  `0004_route.sql`; `crates/crank-engine/src/record.rs`, `lap.rs`; `crates/crank-core/src/recorder.rs`, `library.rs`,
  `dto.rs`; `crates/crank-domain/src/distributions.rs`, `wbal.rs`, `workout/compile.rs`, `workout/compiled.rs`;
  `app/src/athleteHr.ts`, `app/src/ride/hrZone.ts`.
