# Workout text DSL

`crank_domain::workout::parse_dsl(text, ftp, &mut ids)` returns a `Result<DslDoc, DslError>`: the text's
variable declarations (`DslDoc.vars`) and its tree (`DslDoc.nodes`); `print_dsl(vars, nodes)` turns them back
into canonical text. The two round-trip: `parse_dsl(print_dsl(v, t), ftp, &mut ids)` equals `(v, t)` structurally (ids
aside), and `print_dsl` of that is byte-identical. Loosely inspired by intervals.icu.

Variables (`$thr = 95%`, [ADR-0008](adr/0008-dsl-auto-ramps-variables.md) §2.6–§2.11, #742) and auto ramps pinned to
the neighbouring block (`ramp auto-75%`, ADR-0008 §2.1–§2.5, #743) are implemented; see [Variables](#variables) and
[Auto ramps](#auto-ramps).
Ranged repeats that end on a ride-time HR condition (`3..10x[hr>=170](…)`, [ADR-0010](adr/0010-workout-language-ranged-repeats.md),
#736) are implemented in the domain (#746): grammar, tree, compiling at the maximum, the length and TSS ranges and their
errors; see [Ranged repeats](#ranged-repeats), and the condition's evaluator `workout::until` (#747: the 5 s hold, the
latch, the decision points and the HR-loss rule, ADR-0010 §2.4, §2.5, §2.7). A ranged set does not yet end on its
condition during a ride: the engine, the app and the analysis are #748–#750, so until #748 a ranged set rides all its
`max` reps.

```text
"Warm-up" 8m ramp 45-75% 90rpm
3m 60%
"VO2 sets" 3x[+5w](5x(30s 125%, 15s 50%), "Recover" hr<118 2m..4m 40%)
"Threshold" 2x[!last](4m 95% 90-95rpm, 2m 55%)
"Cool-down" 5m ramp 60-40%
```

## Grammar

```ebnf
workout   = sep* { decl sep+ } [ item { sep+ item } ] sep* ;   (* decl: see Variables *)
sep       = "," | ";" | newline ;              (* all three are equivalent *)
item      = [ label ] ( repeat | step ) ;
label     = '"' { char | '\' any } '"' ;      (* '\' any = that character, a newline included; a raw newline is unterminated *)

repeat    = ( COUNT | RANGE ) "x" [ "[" option { [","] option } "]" ] "(" workout ")" ;
RANGE     = END ".." END ;                     (* min..max reps, 1 ≤ min < max: see Ranged repeats *)
option    = SIGNED "w"                         (* progression.wattsPerRep, e.g. +5w, -10w *)
          | SIGNED "%"                         (* progression.pctPerRep (% FTP), e.g. +2% *)
          | "!last"                            (* skipLastRest *)
          | "hr>=" INT ;                       (* until.trigger, a RANGE's end condition, bpm *)

step      = end attr* ;                        (* exactly one power target is required *)
end       = DURATION                           (* { kind: "time" } *)
          | NUMBER "kj"                        (* { kind: "kj" } *)
          | "lap"                              (* { kind: "lap" } open-ended, ends on skip *)
          | "hr<" INT DURATION ".." DURATION ; (* { kind: "hr_recovery", targetBpm, minS, maxS } *)
attr      = target | cadence | flag ;
target    = NUMBER "%"                         (* pct_ftp *)
          | NUMBER "-" NUMBER "%"              (* range (lo ≤ hi), % FTP; ERG uses the midpoint *)
          | "ramp" NUMBER "-" NUMBER "%"       (* ramp from → to, may descend *)
          | "ramp" rend "-" rend               (* auto ramp, at least one end "auto": see Auto ramps *)
          | INT "w"                            (* watts *)
          | INT "bpm"                          (* hr target: power is steered to hold this HR *)
          | "free" ;
cadence   = INT [ "-" INT ] "rpm" ;            (* 90rpm ⇒ {lo: 90, hi: 90} *)
flag      = "!lower" | "!cap" | "!coach" ;     (* hr_recovery onUnreachable; default !lower *)

DURATION  = [ INT "h" ] [ INT "m" ] [ INT "s" ] ;   (* at least one part: 30s 4m 1h 1m30s 1h5m *)
COUNT     = INT ;  SIGNED = ("+" | "-") NUMBER ;  NUMBER = INT [ "." INT ] ;
comment   = "#" … end of line ;
```

Tokens are separated by whitespace or by `( ) [ ] , ; "`. Keywords and units are
case-insensitive (`4M`, `RAMP`, `LAP` are accepted; printing emits lower case).

## Variables

Declarations come before the first block, one per line (or separated as items are), and a declaration may use only
the variables declared above it: there are no forward references, so no cycles. One scope, the whole workout; an
unused variable is kept. Arithmetic is allowed in declarations only; a block uses a variable by name.

```text
$thr = 95%
$on = 4m
$rest = $on / 2
$sets = 3
$tempo = $thr - 10%

"Warm-up" 10m ramp 45%-$thr
"Threshold" $sets x[!last]("On" $on $thr 90rpm, "Off" $rest 55%)
"Cool-down" 5m ramp $tempo-40%
```

```ebnf
decl      = VAR "=" expr ;                           (* spaces around "=": $thr=95% is refused *)
VAR       = "$" letter { letter | digit | "_" } ;    (* ASCII, case-sensitive, at most 32 characters after "$" *)
expr      = term { ( "+" | "-" ) term } ;            (* binary operators are standalone words *)
term      = factor { ( "*" | "/" ) factor } ;
factor    = "-" factor | literal | VAR | "(" expr ")" ;  (* "-" attached (-5w, -$x) or a standalone prefix word *)
literal   = NUMBER "%" | NUMBER "w" | DURATION | NUMBER ;  (* % FTP, watts (decimals allowed), seconds, a number *)

(* where a block uses a variable; each is one word unless a space is shown *)
end       = … | VAR ;                                (* a duration *)
bound     = DURATION | VAR ;                         (* hr<118 $min..$max, hr<118 $z..4m *)
target    = … | VAR                                  (* % FTP gives a % target, watts a w target *)
          | pend "-" pend                            (* a range with at least one VAR: $lo-$hi, $lo-80%, 60%-$hi *)
          | "ramp" pend "-" pend ;                   (* ramp $a-$b, ramp $a-75%, ramp 45%-$b *)
pend      = NUMBER "%" | VAR ;                       (* % FTP only; every number carries its own % *)
repeat    = … | VAR " " "x" [ options ] "(" workout ")" ;   (* $sets x(…): two words *)
END       = COUNT | VAR ;                            (* a RANGE's ends: $lo..10x, 3..$hi x, $lo..$hi x *)
option    = … | "+" VAR                              (* [+$p]: watts or % FTP *)
          | "hr>=" VAR ;                             (* [hr>=$hrv]: a plain number, bpm *)
```

**Types** are the unit of the value, with no annotations: % FTP (`95%`), watts (`250w`), duration (`4m`, `1m30s`)
and a plain number (`3`, `0.5`). `+` and `-` take two values of one type, `*` a value and a plain number (either
order), `/` a value divided by a plain number. % FTP and watts never combine, so `$thr - 10%` is percentage points
(95 % → 85 %); the relative form is `$thr * 0.9`. Cadence, heart rate and kJ take no variables.

**Exact arithmetic.** Declarations are evaluated as exact rationals (`num_rational::Ratio<i128>`, checked), so
`$d = 1m30s * 1.1` is exactly 99 s. A literal or a result outside that range is `NumericOverflow`, a zero divisor
`DivisionByZero`.

**Rounding, once, at each use**, to the printer's precision for that position (ties towards +∞): a `w` target to
whole watts (`5m $a` with `$a = 250w / 3` is 83 W), `%` targets, range and ramp ends and progressions to 0.001
(`100% / 3` is 33.333 %). No intermediate value is rounded: `$a = 250w / 3`, `$b = $a * 3` gives exactly 250 W.
Durations and repeat counts are never rounded: a duration must be whole seconds, 0 or more (a 0 s time step is the
compiler's `InvalidDuration` issue, `hr<118 0s..4m` is valid), a count a whole number ≥ 1. A power must be 0 or
more, a range ordered and at most 400 % FTP, as for a literal; a progression may be negative (`$drop = -5w`, then
`[+$drop]`).

**The tree keeps names.** A field a block can bind is a `Num`: a number, or `{ "var": "thr" }` (serde untagged;
TypeScript `number | { var: string }`), in `StepEnd::Time.s`, `HrRecovery.{min_s, max_s}`, every `PowerTarget` power
field, `RepeatNode.count`, `Progression.{watts_per_rep, pct_per_rep}` and a ranged repeat's `Until.min` and
`Trigger::HrAtLeast.bpm` (a plain number used as whole bpm). `Workout.vars` holds the declarations
(`VarDecl { name, expr }`, `Expr` = `lit` (its exact decimal text and unit) | `var` | `neg` | `bin`); it defaults to
empty, so every stored workout reads unchanged. `resolve_vars(&Workout)` evaluates the declarations and returns the
tree with only literals; `compile_workout` runs it first when the workout declares or uses a variable, and its
`ResolveError` (an unknown name, a mismatched type, a value its field cannot hold, for a tree built or deserialised
directly) is `CompileError::Resolve`. The ride snapshot keeps the workout as written.

**Bounds** (stack safety, like `MAX_NESTING_DEPTH`): at most 100 declarations (`MAX_VARIABLES`,
`TooManyVariables { max }`), an expression at most 32 levels deep (`MAX_EXPRESSION_DEPTH`, `ExpressionTooDeep { max }`;
every operator, unary minus and parenthesis is a level, so `1w + 1w + …` of 33 operators is refused too), names of at
most 32 characters (`MAX_VARIABLE_NAME`, `VariableNameTooLong { max }`). Each is accepted at its limit and refused one
past it.

**Backward compatibility.** The lexer is unchanged, so `$thr`, `=` and the operators are ordinary words; the parser
gives a new meaning only to words holding `$` and to the standalone words `=`, `*`, `/`, `+`, `-` inside a
declaration, none of which a valid text held before. Every text that parsed before parses to the same tree and
prints byte-identically.

## Auto ramps

A ramp end written `auto` takes its power from the block next to it on the ridden timeline (ADR-0008 §2.1–§2.5):

```text
"Warm-up" 10m ramp 45%-auto
"Threshold" 3x[+5w](4m 100%, 30s ramp auto-auto, 2m 55%)
"Cool-down" 5m ramp auto-40%
```

```ebnf
rend      = NUMBER "%" | VAR | "auto" ;            (* every number carries its own %; VAR: % FTP *)
```

`auto` is a keyword (case-insensitive, printed lower case) valid only as a ramp end. In a ramp with `auto`, as in one
with a variable, the `%` sits on the number (`ramp 45%-auto`); a ramp between two numbers keeps today's single
spelling `ramp 45-75%`. The tree holds `PowerTarget::AutoRamp { from, to }` (`Option<Num>`, `None` for `auto`;
JSON `{"kind": "auto_ramp", "from": null, "to": 75}`); the parser never builds one with two numbers.

**Pinning** works on the compiled, flattened timeline, for each occurrence of the ramp: a pinned **start** takes the
previous block's `power_to`, a pinned **end** the next block's `power_from`, with repeats, progression and `!last`
applied. So the neighbour is a steady step's power (a range's midpoint), an explicit ramp's adjacent end, a repeat's
last *played* block (progression included, the second-last child when `!last` skips the last) or its first child in
iteration 0, inside a repeat the previous or next iteration's block, and an `hr<…` recovery's planned power. Watts and
% FTP mix: `ramp auto-90%` after `5m 200w` starts at 200 W. `3x(1m ramp auto-120%, 2m 50%)` ramps from the block
before the repeat in the first iteration and from 50 % in the others.

**Progression and phase.** A pinned ramp is never progressed: its pinned end follows the progressed neighbour, its
number end stays as written. Its phase and work classification use only its number ends: `ramp 90%-auto` is work,
`ramp 40%-auto` is not, `ramp auto-auto` never is; a label with "warm"/"cool" still forces the phase. In the
no-work fallback (every block within 95 % of the strongest is work) an auto ramp counts with its number end alone,
and `ramp auto-auto` takes no part, like `free`. So a phase never depends on a pinned end.

**Compiled blocks** carry `pinned_from` / `pinned_to` (`pinnedFrom` / `pinnedTo`), the ends written `auto`; both are
omitted when false, so a compiled snapshot without auto ramps is unchanged. The engine ignores them.

**Errors.** An end that cannot be pinned is a `ValidationIssue` of severity `Error` on the ramp's `node_id`, which
disables Ride this; each is reported once per node and kind, not per occurrence. The block is still drawn: an
unresolved end at the ramp's other end, an `auto-auto` with neither end resolved at 50 % FTP (display only).

| case | kind | message |
| --- | --- | --- |
| pinned start, no block before it (`5m ramp auto-80%` first) | `AutoRampNoNeighbour` | Ramp start 'auto' has no block before it — give the start a number, e.g. ramp 40%-auto |
| pinned end, no block after it | `AutoRampNoNeighbour` | Ramp end 'auto' has no block after it — give the end a number, e.g. ramp auto-40% |
| next to `free` | `AutoRampUnplannedNeighbour` | Ramp 'auto' cannot follow or lead into a free ride block: it has no planned power |
| next to a heart-rate target (`140bpm`) | `AutoRampUnplannedNeighbour` | Ramp 'auto' cannot follow or lead into a heart-rate block: its power is set during the ride |
| a pinned end meeting the next ramp's pinned start (`ramp 40%-auto, ramp auto-auto`), on the first ramp | `AutoRampFacing` | This ramp's 'auto' end meets the 'auto' start of the next ramp ('<its label, or its text>') — give one of these ends a number |
| the same ramp in consecutive iterations (`3x(1m ramp auto-auto)`) | `AutoRampFacing` | This ramp is pinned to itself across the repeat: its 'auto' end meets its own 'auto' start in the next iteration — give one of them a number |
| an `auto_ramp` with two numbers (a tree built or deserialised directly) | `AutoRampNotPinned` | Ramp has no 'auto' end |

Valid: `5m 50%, 30s ramp auto-auto, 10m 95%` (a bridge) and `ramp 40%-80%, ramp auto-60%, ramp auto-90%` (each `auto`
start meets a number end). Every pinned end is one look-up: a neighbour's adjacent end is never `auto`, so there are
no chains. A pin is worked out at compile time only; the coach's and the rider's ride-time changes apply to the
compiled blocks (ADR-0008 §2.13), and re-pinning after the rider's `repeat_once` is #745. A pin across a ranged
repeat's end is refused as `PinAcrossRangedRep` (see [Ranged repeats](#ranged-repeats)).

Parse errors of `auto` (with the variables' ones below): `ramp 45-auto` is `MissingPercent` ("Write the % on the
number in a ramp with 'auto', e.g. ramp 45%-auto", the word selected), and `auto` anywhere but a ramp end
(`5m auto`, `5m auto-80%`, `5m $a-auto`) is `AutoOutsideRamp` ("'auto' is only a ramp end, e.g. ramp auto-75%",
the `auto` selected). For the editor's "did you mean" fixes (ADR-0011, #757) the vocabulary is: `auto` is a ramp end
only; its fix is the ramp form the message names, and a bare number beside `auto` gets its `%`.

## Ranged repeats

A ranged repeat rides at least `min` and at most `max` reps and ends after the rep in which its condition has held
(ADR-0010 §2.3–§2.5):

```text
"Warm-up" 10m ramp 45-70%
"VO2 HR sets" 3x("Pump" 3..10x[hr>=170, !last](30s 120%, 15s 50%), "Long rest" 4m 40%)
"Cool-down" 8m ramp 55-40%
```

`3..10x[hr>=170](…)` is 3 to 10 reps ending once HR has reached 170 bpm. The range sits in the count position and
needs exactly one condition; a condition needs a range; `min` is at least 1 and below `max`. With variables the
upper end follows ADR-0008's count rule, `x` glued after a number and spaced after a variable: `$lo..10x[…]`,
`3..$hi x[…]`, `$lo..$hi x[hr>=$hrv](…)`; `$lo..10 x` and `3..10 x` are refused as `3 x(…)` is. The only v1
condition is `hr>=N` (bpm, held 5 consecutive watched seconds, `TRIGGER_HOLD_S`), watched only in the work blocks of
reps `min` and later: blocks of the compiler's phase `work` (≥ 80 % FTP, or the strongest blocks of a ride with none),
with ranged sets nested inside at their `min` (a trigger must be watchable however they end). Progression applies per rep index as for any repeat; `!last` drops the final rep's last child,
whichever rep that turns out to be. Ranged repeats nest in fixed ones and in each other.

**Canonical printing:** `3..10x[hr>=170, +5w, !last](…)`: the condition first, then today's options in today's order.
Every text that parsed before parses to the same tree and prints byte-identically.

**Tree:** `RepeatNode.until: Option<Until>` with `Until { min: Num, trigger: Trigger }` and `Trigger::HrAtLeast { bpm:
Num }` (JSON `"until": {"min": 3, "trigger": {"kind": "hr_at_least", "bpm": 170}}`); `count` is the maximum. `until`
defaults to `null`, so every stored tree reads unchanged; like `Workout.vars` it is always written (`"until": null`),
because a conditionally omitted field would split the generated TypeScript type.

**Compilation** (ADR-0010 §2.6, §2.8) expands a ranged repeat to its `max`, so the blocks, `path`/`iteration`,
progression and phases are exactly those of `count = max`, and every gate runs on the maximum: the errors, the
health-cap start guard (#218), W′bal, `ExpansionLimit` and `TraceLimit` (and #627's ERG reachability warning once it
lands). What is new:

- `FlatBlock.ranged: Option<RangedRep { group_depth, rep, min, max }>` on every block the ride may drop: each block
  of a rep beyond `min`, and with `!last` the last child of rep `min`. `rep` is 0-based and `group_depth` indexes
  `iteration`; inside nested ranged groups the outermost one that may drop the block is named. Omitted when `None`.
- `CompiledWorkout.ranged_groups`: one `RangedGroup { path, iteration, node_id, min, max, trigger, skip_last_rest }`
  per instance (DESIGN §17.1's `GroupId`: one per enclosing iteration), in timeline order; omitted when empty.
- `total_s` is the maximum; `total_range_s[0]` is the length with every ranged instance at its `min`.
- `CompiledWorkout.tss_range = Some([lo, hi])`: the TSS with every ranged instance at its `min` and at its `max`,
  each from the same compiler with those fixed counts, sorted ascending. It is not a bound: an added rep changes the
  30 s NP windows across its seams, so the shortest plan can score above the longest, and a count in between can land
  slightly outside the pair (`30s 100%, 1..3x[hr>=170](6s 80%, 3s 0%), 30s 100%`: 2 reps score 1.5, the pair is
  1.6–1.6; ADR-0010 §2.8). It is `None` (and omitted) without ranged repeats, where `tss` is exact, so a snapshot
  compiled before ranged repeats reads unchanged; `tss_ends()` gives `[tss, tss]` then (its ends, not bounds). ADR-0010 writes the field
  as `[f64; 2]`; the `Option` is what lets an old snapshot read without inventing a range. IF and time in zone are at
  the maximum.

**Validation** (each an `Error` on the repeat's or the ramp's `node_id`, once per node; `TriggerOutsideRange` is a
`Warning` instead when the bound it crosses is an estimate or a fallback, as for `hr<`, ADR-0009 §2.1.4):

| case | kind | message |
| --- | --- | --- |
| `3..10x[hr>=195](…)` at max HR 190 | `TriggerOutsideRange` | HR trigger 195 bpm is outside 50–190 |
| no work block in reps `min` and later, or no run of adjacent work blocks as long as the 5 s hold (`3..10x[hr>=170](4s 120%, 15s 50%)`) | `TriggerNotWatched` | 'hr>=170' is watched only during work (≥ 80 % FTP) from rep 3 on and must hold 5 s: this set has no such work |
| a pinned start on the block played first after the set (`10m 50%, 3..10x[hr>=170, +5w, !last](30s 120%, 15s 50%), 2m ramp auto-40%`) | `PinAcrossRangedRep` | 'ramp auto-40%' starts after a ranged set (3..10 reps), so its start would depend on how many reps are ridden. Write its start power (e.g. 'ramp 120%-40%') or pin its end instead. The example is the neighbour's written power (an auto ramp's pinned end), left out when it has none (`free`, a heart-rate target). |
| a pinned end on the block played last in a rep (`3..10x[hr>=170, !last](30s 120%, 10s ramp 100%-auto, 15s 50%)`) | `PinAcrossRangedRep` | 'ramp 100%-auto' can end a rep of a ranged set (3..10 reps), so its end would depend on whether the set goes on. Write its end power (e.g. 'ramp 100%-50%') or pin its start instead. |
| a tree (not text) whose range is not `1 ≤ min < max` | `InvalidRepeatCount` | Repeat range must be whole numbers with 1 ≤ min < max (got 5..5) |

The power each `PinAcrossRangedRep` message suggests is the written power (without progression) of the block the
ramp meets at the set's minimum. A pinned start on a rep's first child, a pin between two children of a rep, a
pinned end on the block before the set and, with `!last`, a pinned end on the last child are unaffected (ADR-0010
§2.2), except that a set which both starts and ends an outer iteration puts its first child after the previous
iteration's set (`3x(3..10x[hr>=170](30s ramp auto-120%, 15s 50%))` is refused).

## Compilation semantics (owned by #69)

- **Nested repeats** flatten depth-first; `FlatBlock.path` holds child indices into the tree and
  `iteration` the rep counter of every enclosing repeat.
- **`!last` (skipLastRest)**: on the final iteration the repeat's *last child* is skipped (only if
  the repeat has more than one child) — typically the rest after the last interval.
- **Progression** `[+5w]` / `[+2%]`: rep *i* (0-based) adds *i*·value to every **work** step
  (≥ 80 % FTP) inside, cumulatively through nested repeats. Rests are not progressed.
- **`hr<118 2m..4m 40%`**: ride at 40 % until HR < 118 bpm, but never shorter than 2 min nor
  longer than 4 min. If the fitted HR asymptote stays above the target, `onUnreachable` decides:
  `!lower` (default) drops the recovery power by 25 %, `!cap` just runs to the max,
  `!coach` asks the coach (a pending `replan` nudge; accept = end the block now).
  The compiled duration is an estimate (usual τ), `durRangeS = [min, max]`.
- **`lap`**: expected 5 min, range 30 s – 30 min; the ride moves on when the rider skips (`S`).
- **`10kj`**: duration estimated from the target power; in the ride it ends when the block's
  work reaches the target.
- **Phases**: work = ≥ 80 % FTP; easy blocks before the first work block are `warmup`, after the
  last one `cooldown`, in between `recovery`; `hr<` steps are `recovery`, `free` is `free`.
  Labels containing "warm"/"cool" force warm-up/cool-down. An auto ramp is classified by its number
  ends only (see [Auto ramps](#auto-ramps)).

## Canonical printing

`print_dsl` emits one top-level item per line and comma-separated items inside repeats; durations
are normalised (`90s` → `1m30s`, `3600s` → `1h`), options print as `[+5w, +2%, !last]`, the
default `!lower` flag is omitted, labels are re-quoted with `\`, `"` and a newline escaped by `\`, so
every label prints to text that reads back as the same label. Comments and blank lines are not kept.
Declarations print first, one per line in declaration order (`$name = expr`, one space around `=` and every binary
operator, parentheses only where the tree needs them: `$a - ($b - $c)` keeps them, `($a * 2) + $b` prints
`$a * 2 + $b`; literals in their canonical forms, `90s` → `1m30s`, numbers, `%` and `w` exactly as the shortest decimal
of their value (`090.50%` → `90.5%`, `0.0004%` stays `0.0004%`: only a use rounds), unary minus attached,
`-(…)` before parentheses), then a blank line, then the blocks. A use prints its `$name`, never its value; a
workout without declarations prints exactly as before.

## Errors

On failure `parse_dsl` returns `Err(DslError { kind, message, offset, length })` where `offset/length`
select the offending token in the original text (length 0 = end of input; an unclosed `(` points
at the opening parenthesis). Match the typed `DslErrorKind` to handle failures;
`message` is display text retained for exact TS parity, not a discriminator.
Kinds distinguish all reachable error classes; invalid repeat counts, reversed
recovery bounds and implausible intensities also carry numeric details. Examples:

| text | message | highlighted |
| --- | --- | --- |
| `3x(1m 120%, 1m 50%` | Unclosed '(' — missing ')' | `(` |
| `5q 120%` | Expected a duration (30s, 4m, 1m30s), kJ (10kj), 'lap', 'hr<N' or a repeat (3x(...)); got '5q' | `5q` |
| `10m` | Missing power target (e.g. 120%, 250w, 50-75%, ramp 50-75%, 140bpm, free) | `10m` |
| `hr<120 4m 40%` | Expected min..max duration after 'hr<120', e.g. 2m..4m | `4m` |
| `5m 900%` | 900 % FTP is implausible (max 400 %) | `900%` |
| `10 50%` | '10' needs a unit: 30s, 4m, 1h, 10kj — or '10x(...)' for a repeat | `10` |

Ranged repeats (ADR-0010 §2.11; tested with their spans in `crates/crank-domain/tests/ranged_repeats.rs`):

| text | kind | message | highlighted |
| --- | --- | --- | --- |
| `3..10x(30s 120%, 15s 50%)` | `RangeWithoutTrigger` | A rep range needs an end condition, e.g. 3..10x[hr>=170](…) | `3..10x` |
| `10x[hr>=170](30s 120%)` | `TriggerWithoutRange` | 'hr>=170' needs a rep range, e.g. 3..10x[hr>=170](…) | `hr>=170` |
| `5..5x[hr>=170](30s 120%)` | `InvalidRepRange { min, max }` | A rep range needs min below max (5..5); write 5x(…) for a fixed count | `5..5x` (`$lo..$hi x` with a variable) |
| `3..10x[hr>=170, hr>=175](…)` | `DuplicateTrigger` | A repeat has one end condition ('hr>=170'); remove 'hr>=175' | `hr>=175` |
| `3..10 x[hr>=170](…)` | `MissingUnit` | Write the 'x' right after the number: 3..10x(…) | `3..10` |
| `$lo..$hi[hr>=170](…)` | `MissingUnit` | '$lo..$hi' needs ' x' for a repeat: $lo..$hi x(…) | `$lo..$hi` |
| `0..3x[hr>=170](…)` | `InvalidRepeatCount { count }` | Repeat count must be ≥ 1 | `0` |

Variables and `auto` (ADR-0008 §2.14; each with its typed kind, all tested with their UTF-16 spans in
`crates/crank-domain/tests/dsl_vars.rs` and `auto_ramps.rs`). A fault of one variable inside a word (`$lo-$nope`, `$min..$max`) selects
that variable; a fault of the form selects the word:

| text | kind | message | highlighted |
| --- | --- | --- | --- |
| `4m $thr` (not declared) | `UnknownVariable` | Unknown variable '$thr' — declare it before the first block, e.g. $thr = 95% | `$thr` |
| `$a = $b * 2`, then `$b = 1m` | `UnknownVariable` | Unknown variable '$b' — a declaration can use only variables declared above it | `$b` |
| `3m 60%`, then `$x = 1m` | `DeclarationAfterBlock` | Variables are declared before the first block | `$x` |
| `"lbl" $a = 5m` | `LabelledDeclaration` | A declaration has no label — put the label on a block | `"lbl"` |
| `$thr = 95%` twice | `DuplicateVariable` | '$thr' is already declared | the second `$thr` |
| `$d = 4m` and `10m $d` | `VariableTypeMismatch` | '$d' is a duration (4m); a power target is expected here, e.g. 95% or 250w | `$d` |
| `$p = 250w` and `5m ramp $p-75%` | `VariableTypeMismatch` | '$p' is in watts; a ramp is in % FTP | `$p-75%` |
| `$p = 250w` and `5m $p-80%` | `VariableTypeMismatch` | '$p' is in watts; a range is in % FTP | `$p-80%` |
| `$a = 95% + 250w` | `MismatchedUnits` | Cannot add % FTP and watts | `+` |
| `$a = 4m * 2m` | `InvalidProduct` | A duration can be multiplied only by a plain number | `*` |
| `$a = 95% / 4m` | `InvalidQuotient` | A % FTP value can be divided only by a plain number | `/` |
| `$a = 1m / 0` | `DivisionByZero` | Division by zero | `/` |
| `$n = 7 / 2` and `$n x(…)` | `InvalidRepeatCount` | Repeat count '$n' is 3.5; it must be a whole number ≥ 1 | `$n` |
| `$n = 0` and `$n x(…)` | `InvalidRepeatCount` | Repeat count '$n' is 0; it must be a whole number ≥ 1 | `$n` |
| `$d = 4m / 7` and `$d 90%` | `FractionalDuration` | '$d' is 34.286 s; a duration must be whole seconds | `$d` |
| `$d = 1m - 2m` and `$d 50%` | `NegativeDuration` | '$d' is -60 s; a duration must be 0 or more | `$d` |
| `$e = 40% - 50%` and `5m $e` | `NegativePower` | '$e' is -10 % FTP; a power must be 0 or more | `$e` |
| `$lo = 80%`, `$hi = 60%` and `5m $lo-$hi` | `ReversedPowerRange` | Range low end is above high end (use 'ramp 80-60%' for a descending ramp) | `$lo-$hi` |
| `$a = $b-30s` | `UnspacedOperator` | Put spaces around '-' in an expression: $b - 30s | `$b-30s` |
| `$thr=95%` | `UnspacedEquals` | Put spaces around '=': $thr = 95% | `$thr=95%` |
| `$1x = 3` | `InvalidVariableName` | A variable name starts with a letter, e.g. $thr, $rest_2 | `$1x` |
| `ramp $a-75` / `$lo-80` | `MissingPercent` | Write the % on the number next to a variable, e.g. ramp $a-75% | `$a-75` / `$lo-80` |
| `ramp 45%-75%` | `RedundantPercent` | Write a ramp between two numbers as ramp 45-75% | `45%-75%` |
| `ramp 45-auto` | `MissingPercent` | Write the % on the number in a ramp with 'auto', e.g. ramp 45%-auto | `45-auto` |
| `5m auto` | `AutoOutsideRamp` | 'auto' is only a ramp end, e.g. ramp auto-75% | `auto` |
| `$p = 250w` and `5m ramp $p-auto` | `VariableTypeMismatch` | '$p' is in watts; a ramp is in % FTP | `$p-auto` |
| `5m 60%-80%` | `RedundantPercent` | Write a range between two numbers as 60-80% | `60%-80%` |
| `$p = 5w` and `3x[-$p](…)` | `InvalidProgressionVariable` | Write a falling progression as a negative variable: $p = -5w, then [+$p] | `-$p` |
| `$a = 5w 3w` | `ExpectedOperator` | Expected an operator (+, -, *, /) or the end of the declaration; got '3w' | `3w` |
| `$a = 5q` | `ExpectedExpression` | Expected a value (95%, 250w, 4m, 3) or a variable; got '5q' | `5q` |
| `$a = (5w + 3w` | `UnclosedParenthesis` | Unclosed '(' — missing ')' | `(` |

## Ids

`parse_dsl` takes an explicit `&mut impl FnMut() -> String` ID source. The domain
has no hidden counter, clock or randomness. The caller owns uniqueness: reuse one
source across parses for fresh unique identities, or reset it for reproducible
identities. Successful parses consume one ID per node; a parse error may consume
IDs for earlier nodes, while a lexical error consumes none. For example:

```rust
let mut next = 0;
let mut ids = || { next += 1; format!("workout:{next}") };
let nodes = crank_domain::workout::parse_dsl("1m 50%", 280.0, &mut ids)?.nodes;
```

## Tree-helper ownership

When syncing text → tree in an editor, carry selection by tree path, not by ID.
`re_id` and `find_node` (#152) are ported from the reference `reId` / `findNode`
and live in `workout/tree.rs`. They are editor/tree utilities, not compiler
dependencies: the reference compiler imports neither.

- `re_id(nodes, &mut ids) -> Result<Vec<WorkoutNode>, TreeError>` deep-copies a
  subtree (snippet insertion, duplication) and replaces the ID of every step and
  repeat with one drawn from the caller-owned `ids` source, requested in
  pre-order (a repeat before its children, siblings in order). Everything but IDs
  is preserved exactly. The helper does not check uniqueness: supply a source that
  is fresh across the whole workout (the reference's `uid` is a global counter;
  the Rust port has none). Repeats nested deeper than `MAX_NESTING_DEPTH` return
  `TreeError::NestingTooDeep` before any ID is consumed, as the compiler does.
- `find_node(nodes, id) -> Option<&WorkoutNode>` is a depth-first pre-order
  lookup. With duplicate IDs the first match in that order wins (a repeat is
  tested before its children), as in the reference; a missing ID gives `None`.
  It is iterative and safe on trees of any depth.

`withoutIds` is a private Rust test helper; it is not a production API.
Reference parity is tested against `tests/fixtures/tree_helpers.json`, generated
from the frozen TS by `tests/fixtures/export-tree-reference.test.ts` (random TS
IDs are reduced to their `s`/`r` kind prefix).

## Rust port notes (ADR-0001 §3–4, #68)

The frozen reference remains in `shared/`; this document is the production grammar.
The domain contract derives serde and, with feature `specta`, `specta::Type`.
Optional fields serialize as `null` as §4 requires; the frozen mock omits them.
Parity tests normalize only those schema-defined optional fields on the reference.
All numbers use `f64` to retain JavaScript numeric semantics (a bindable field is a `Num`, whose literal is
that `f64`). The frozen TS reference has no variables: parity covers today's grammar only, and evaluation exists only
in the Rust core. Parity tests load
`tests/vectors/schema.json` from #74 directly: repeat counts and UTF-16 spans
compare as exact integral integers; physical quantities (including whole-valued
durations, watts, HR and cadence) use §3's relative `1e-12` / absolute `1e-15`
tolerance. Both compared documents must have full schema coverage before any
mismatch is returned; unknown fields and numeric classifications fail loudly.
Error spans count UTF-16 code units, not UTF-8 bytes or Unicode scalar values.

The unreachable non-EOF check after `parseSeq(null)` in `dsl.ts:121` and the
unlabelled EOF alternative in `dsl.ts:152` are deliberately omitted: sequence
parsing consumes all top-level items and handles bare EOF before item parsing.
The dangling-label EOF error remains reachable and covered.

The printer rounds durations, watts and HR to integers, and percentages, kJ and
progression to three decimal places, using JavaScript's ties-towards-positive-
infinity rule. Structural round trips apply to DSL-representable trees: positive
integer step durations, integer HR/watts/cadence/count, decimal precision within
three places, ordered ranges, nonempty repeats, at least one progression field
when present, and absent or true `skipLastRest`. Labels survive re-quoting
whatever they hold. Generated property tests cover every target/end form,
labels, cadence, signed progression, and nested repeats under these constraints.

Canonical number-format parity is bounded to finite numeric magnitudes whose
printed values remain below `1e21` in absolute value. Decimal fields round to
three places, so their smallest nonzero printed magnitude is `0.001`; the JS
exponent threshold below `1e-6` cannot occur. JS switches to exponent notation at
`1e21`, while Rust Display remains decimal. The parser accepts finite numbers
outside this bound; printing/round-trip parity is not promised there. Integers above `2^53 - 1` also inherit JS's loss of integer
precision. Whole-number fields use shortest decimal formatting after rounding,
rather than fixed precision, and both signs of zero print as `0`.

## Rust input safety bounds

The Rust parser accepts at most `MAX_NESTING_DEPTH` (32) enclosing repeats;
32 repeats around a step succeed, while a 33rd returns
`DslErrorKind::NestingTooDeep { max: 32 }` at that repeat's count token.
This is a Rust-side stack-safety bound absent from the frozen TS reference.
Both the maximum-depth success and a 2,000-level rejection are tested on a
256 KB worker stack in the default nextest gate. That guarantee is measured on
debug builds (the worst case for frame size); a 64 KB stack overflows.
Sibling items do not consume nesting depth. The bound also limits the depth of
trees returned by the parser; callers constructing trees directly must manage
their own traversal depth (`re_id` rejects trees past the bound; `find_node` is
iterative).

Numeric literals that overflow `f64` and duration arithmetic that produces
infinity return `DslErrorKind::NumericOverflow` instead of an infinite AST
field. This Rust-side restriction also differs from the TS reference.
Overflowing literals are rejected during lexing without consuming IDs;
duration arithmetic errors can consume IDs for preceding nodes.
Default-gate properties exercise arbitrary Unicode strings and the DSL alphabet,
including both closed and unclosed deep repeats, asserting completion with
success or a typed error. Each property runs 256 cases; DSL-alphabet bodies
are bounded to 2,048 characters and generated nesting to 2,048 levels.

## Grade profiles (routes)

A route's grade profile is a sibling grammar, not an extension of this one (ADR-0005 §2.2.5, §3): it shares
this lexer, labels, separators, comments, `N x(...)` repeats (without `[...]` options) and the error spans
(UTF-16), but a segment is `DIST grade [surface]`, e.g. `"Col" 5km 6.5%, 3km ramp 6.5%..9% gravel`.
Distances are in `km` only (0.001 km resolution); `500m` is refused because `m` is minutes here, and
workout durations, step ends and power targets are refused naming the workout form. A `$x` or `auto` word is refused with
the message and span it always had: the grade grammar gains no variables. Grades are
−25 % to +30 %, segments 0.01 to 100 km, 1 000 km and 32 nesting levels in all. The canonical printer
writes one top-level item per line, lower-case keywords, km with at most three decimals and grades
in their shortest exact form, so parse → print → parse is equal and printing is idempotent
(`crank_domain::route::{parse_grade_profile, print_grade_profile, parse_route_dsl, print_route_dsl}`,
property-tested in `crates/crank-domain/tests/route_dsl.rs` and, near the size limits, `route_r3.rs`).

Input limits (ADR-0005 §2.2.4, the same numbers): the text is at most 256 KiB (UTF-8 bytes,
`MAX_PROFILE_TEXT_BYTES`), a label at most 100 characters (`MAX_LABEL_CHARS`), and the labels of the
expanded route (each repeated segment carrying its own or its repeat's label) at most 1 MiB
(`MAX_EXPANDED_LABEL_BYTES`), computed from the repeat counts before anything is expanded. The
canonical form is bounded too: a profile whose canonical text would exceed 256 KiB is refused when it
is parsed (`CanonicalTooLong`), even if the text as given fits, so every profile the parser accepts
prints to text it accepts again.
