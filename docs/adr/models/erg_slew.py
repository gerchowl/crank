#!/usr/bin/env python3
"""Model of the eased ERG target, ADR-0002 §7.10 (#585), round 19: simple easing, no Ruckig.

The owner's ruling of 2026-11-27 ("Simple easing, no Ruckig."): the commanded target is eased by crank's own
closed-form, rate-, acceleration- and jerk-limited profiles. There is no planning library, so nothing can refuse a
calculation: no twin, no degraded mode, no slow-answer rule, no landable band. Every tick crank takes:
- the commanded target's state: position y in W, velocity v in W/s, acceleration a in W/s²;
- the plan line, in a frame that moves with the line (§7.10.2);
- the rider's limits;
and it samples, one tick (0.25 s) later, a trajectory it computed in closed form when its input last changed:
- the landing (`landing`): a slope change to a peak slope, a cruise at it, then the stop. It lands at rest in the
  line's frame, exactly, with the peak found by bisection on a monotone closed-form displacement;
- the chase and the brake: one slope change (`slope_change`) to a target slope or to rest;
- the meet: the landing in the absolute frame onto a moving point of the line (bisection on the rest point).
Rounds 4-18 put Ruckig 0.19.4 in that loop. Their history is in git (ADR-0002 §7.10, before round 19). The model
checks the properties of §7.10.6 on every tick, and `--report` prints the tables the ADR quotes.

Setup: the standard library only (no Ruckig); any Python ≥ 3.10.
    python3 docs/adr/models/erg_slew.py [--random N] [--seeds a,b] [--invalid N] [--report]
`--invalid N` sets the plans of the invalid-input generator (2 000 by default). Exit 0 means every check passed.
"""
from __future__ import annotations

import math
from collections import deque
import random
import sys
from dataclasses import dataclass, field

DT = 0.25          # one engine tick, s
EPS = 0.5          # W: "on the line" is |R - y| <= EPS
SETTLE_AFTER_TICKS = 20
TOL = 1e-6         # floating-point tolerance of the checks
ROUND_SNAP = 1e-9  # W: a landing this close outside [0, M] is floating-point rounding, snapped, not cut (round 12)
ROOT_STEPS = 200   # at most this many steps of the root finder (the landing's peak slope, the meet's rest point)


@dataclass(frozen=True)
class Tuning:
    """`Tuning.slew` (ADR-0001 §7.2)."""
    rise: int = 20          # W/s, integer
    factor: float = 2.0     # fall = rise × factor, 0.25 grid
    ease: float = 2.0       # s, 0.25 s grid

    @property
    def r_up(self) -> float:
        return float(self.rise)

    @property
    def r_dn(self) -> float:
        return self.rise * self.factor

    @property
    def a_max(self) -> float:
        """Acceleration limit, both directions: from rest to the rising rate in exactly `ease`
        seconds as one S-curve (a triangle of acceleration), a = 2·rise/τ."""
        return 2 * self.r_up / self.ease

    @property
    def j_max(self) -> float:
        """Jerk limit, both directions: j = 4·rise/τ². One pair of limits for every move, so a
        change of direction never changes the limits under a moving state."""
        return 4 * self.r_up / self.ease ** 2


    def valid(self) -> bool:
        return (5 <= self.rise <= 50 and 1 <= self.factor <= 4 and (self.factor * 4) % 1 == 0
                and 1 <= self.ease <= 4 and (self.ease * 4) % 1 == 0 and self.r_dn >= 20)


DEFAULT = Tuning()
CORNERS = [Tuning(5, 4.0, 4.0), Tuning(50, 1.0, 1.0), Tuning(50, 4.0, 1.0), Tuning(50, 1.0, 4.0),
           Tuning(5, 4.0, 1.0), Tuning(20, 1.0, 4.0), Tuning(50, 4.0, 4.0), Tuning(20, 1.0, 1.0)]
GRID = [Tuning(r, f, e) for r in (5, 8, 10, 15, 20, 30, 40, 50) for f in (1.0, 1.25, 1.5, 2.0, 3.0, 4.0)
        for e in (1.0, 1.5, 2.0, 2.75, 3.0, 4.0) if Tuning(r, f, e).valid()]


# ---------------------------------------------------------------- the plan line (§7.10.2)

@dataclass
class Block:
    ticks: int
    frm: float
    to: float

    @property
    def slope(self) -> float:
        return (self.to - self.frm) / (self.ticks * DT)


@dataclass
class Event:
    tick: int
    kind: str     # "offset" (value = multiplier), "cap" (value = M), "skip", "engage" (value = origin)
    value: float = 0.0


@dataclass
class Seg:
    """A piece of the line: value `r0` at tick `k0`, slope `s` W/s, `n` ticks (multiplier applied).
    `joined`: the piece starts where the line already is (a kink, or where the clamp at 0 W or M
    starts or ends), so its start is a vertex, not a discontinuity."""
    k0: int
    r0: float
    s: float
    n: int
    joined: bool = False

    def at(self, k: float) -> float:
        return self.r0 + self.s * (k - self.k0) * DT


def segments(blocks: list[Block], k: int, mult: float, m: float = math.inf) -> list[Seg]:
    """The clamped plan line from tick k on, as canonical pieces. Built from tick 0 every time, so
    the pieces never depend on the tick they are asked for:
    1. each block's line (multiplier applied), joined if it starts where the previous one ended;
    2. collinear joined lines merged into one, its slope recomputed from the merged endpoints, so a
       ramp split into blocks of one slope is bitwise the single block;
    3. each line split where the clamp to [0, M] starts or ends (a clamped piece is flat), and
       merged after the clamp where it continues;
    4. the pieces that end at or before tick k dropped, last (so the result never depends on k)."""
    raw, k0, prev_end = [], 0, None
    for b in blocks:
        if b.ticks > 0:
            joined = prev_end is not None and abs(b.frm * mult - prev_end) < 1e-9
            raw.append((Seg(k0, b.frm * mult, b.slope * mult, b.ticks, joined), b.to * mult))
            prev_end = b.to * mult
        k0 += b.ticks
    lines: list[Seg] = []
    ends: list[float] = []
    for seg, end in raw:
        if lines and seg.joined and collinear(seg.s, lines[-1].s):
            q = lines[-1]
            n = q.n + seg.n
            lines[-1] = Seg(q.k0, q.r0, (end - q.r0) / (n * DT), n, q.joined)
            ends[-1] = end
        else:
            lines.append(seg)
            ends.append(end)
    # A slope within SLOPE_TOL of 0 is 0: float noise in a flat block's endpoints (a file format's,
    # a split's) must not read as a rising or falling line (round 7: 7.7e-14 W/s read as rising
    # held the command 0.75 W above a 0 W line).
    lines = [Seg(q.k0, q.r0, 0.0 if collinear(q.s, 0.0) else q.s, q.n, q.joined) for q in lines]
    out = []
    last = None   # the previous piece, kept or not
    for line in lines:
        kk = line.k0
        while kk < line.k0 + line.n:
            v = line.at(kk)
            state = 0 if v <= 0 else (2 if v >= m else 1)
            end = kk + 1
            while end < line.k0 + line.n:
                w = line.at(end)
                if (0 if w <= 0 else (2 if w >= m else 1)) != state:
                    break
                end += 1
            piece = (Seg(kk, v, line.s, end - kk) if state == 1
                     else Seg(kk, 0.0 if state == 0 else m, 0.0, end - kk))
            if kk == line.k0:
                # A new block: joined only if the clamped line continues there. A block that starts
                # where the unclamped line ended can still jump after the clamp (a ramp that falls
                # from above M within one tick): that is a discontinuity, not a vertex.
                joined = line.joined and last is not None and abs(last.at(kk) - piece.r0) <= VALUE_TOL
            else:
                joined = True   # where the clamp starts or ends inside one line: a vertex
            piece = Seg(piece.k0, piece.r0, piece.s, piece.n, joined)
            out.append(piece)
            last, kk = piece, end
    # Merge first, then drop the pieces that end at or before tick k: dropping first made a merged
    # piece's start depend on the tick that asked (round-7 falsifier, blocker 1).
    return [p for p in merge_collinear(out) if p.k0 + p.n > k]


SLOPE_TOL = 1e-9   # W/s, relative to max(1, |slope|): slopes this close are one slope


def collinear(s1: float, s2: float) -> bool:
    return abs(s1 - s2) <= SLOPE_TOL * max(1.0, abs(s1), abs(s2))


def same_key(a, b) -> bool:
    """Two frame keys are the same input when equal up to floating point: two representations of
    one line (a ramp split into blocks) must not look like a new input (a re-plan, a dropped lead)."""
    if isinstance(a, tuple) and isinstance(b, tuple):
        return len(a) == len(b) and all(same_key(x, y) for x, y in zip(a, b))
    if isinstance(a, float) and isinstance(b, float):
        # Equal first: a cap of +inf (none) is the same input as +inf (round 19's invalid-input generator found that
        # inf - inf = NaN made every tick under no cap a new input, re-planned from the sampled state: P4 missed).
        return a == b or abs(a - b) <= 1e-9 * max(1.0, abs(a), abs(b))
    return a == b


VALUE_TOL = 1e-6   # W: a piece continues the previous one if it starts within this of its value


def merge_collinear(pieces: list[Seg]) -> list[Seg]:
    """After the clamp: a piece is merged into the previous one only if it starts at the tick the
    previous one ends, at its value (within VALUE_TOL), with its slope (within SLOPE_TOL). This joins
    clamped pieces at the same value (two blocks both held at the cap M). The value test matters:
    after the clamp, the line can jump where the unclamped line was continuous (a ramp that falls
    from above M within one tick), and a flat piece at M must not swallow a lower flat block (the
    round-6 falsifier's case: 232.9 W above the plan)."""
    out: list[Seg] = []
    for p in pieces:
        if (out and p.k0 == out[-1].k0 + out[-1].n and collinear(p.s, out[-1].s)
                and abs(out[-1].at(p.k0) - p.r0) <= VALUE_TOL):
            q = out[-1]
            out[-1] = Seg(q.k0, q.r0, q.s, q.n + p.n, q.joined)
        else:
            out.append(p)
    return out


def clamp(v: float, m: float) -> float:
    return min(max(v, 0.0), m)


def line_at(segs: list[Seg], k: int, m: float) -> float:
    """The plan line at tick k as known now (the last block's end value after the plan)."""
    for sg in segs:
        if sg.k0 <= k < sg.k0 + sg.n:
            return clamp(sg.at(k), m)
    last = segs[-1]
    return clamp(last.at(last.k0 + last.n), m) if k >= last.k0 + last.n else clamp(segs[0].at(k), m)


# ---------------------------------------------------------------- the eased command (§7.10.2)

@dataclass
class State:
    y: float
    v: float = 0.0
    a: float = 0.0


def slope_change(v: float, a: float, target: float, t: Tuning) -> list[tuple[float, float]]:
    """The time-optimal jerk-limited change of slope from (v, a) to (target, 0) under a_max and
    j_max, in closed form (no Ruckig): (duration, jerk) segments. The curvature ramps to a peak
    a_p ≤ a_max, holds, and ramps back to 0 (Biagiotti and Melchiorri 2008, §3.4, for the slope).
    Used for the probes (safe braking, the floor, the lead's timing), the chase and the brake, X5's
    stop, and the landing's phases (round 19)."""
    j, amax = t.j_max, t.a_max
    vu = v + a * abs(a) / (2 * j)              # the slope once the curvature is unwound now
    s = 1.0 if target - vu > 0 else -1.0       # the sign of the curvature the change needs
    d, a1 = s * (target - v), s * a            # mirrored: a non-negative change, needing a > 0
    if abs(target - vu) <= 1e-12 and abs(a) <= 1e-12:
        return []
    ap2 = j * d + a1 * a1 / 2
    ap = math.sqrt(max(ap2, 0.0))
    t2 = 0.0
    if ap > amax:
        ap = amax
        t2 = max(0.0, (d - (2 * amax * amax - a1 * a1) / (2 * j)) / amax)
    t1 = max(0.0, (ap - a1) / j)
    t3 = ap / j
    return [(t1, s * j), (t2, 0.0), (t3, -s * j)]


def profile_at(y: float, v: float, a: float, segs: list[tuple[float, float]], tt: float) -> tuple[float, float, float]:
    """The state reached after tt seconds of a profile, then at constant slope (curvature 0). A segment of zero jerk
    whose curvature is floating-point residue (below 10⁻⁹ W/s²) is a cruise at curvature 0 (round 19: the landing's
    cruise follows a slope change ending at curvature ~10⁻¹⁵, which over a cruise of 10⁹ s at a near-zero frame rate
    would move the slope by 10⁻⁶ W/s)."""
    for d, jk in segs:
        if jk == 0.0 and abs(a) < 1e-9:
            a = 0.0
        h = min(d, tt)
        y, v, a = y + v * h + a * h * h / 2 + jk * h ** 3 / 6, v + a * h + jk * h * h / 2, a + jk * h
        tt -= h
        if tt <= 0:
            return y, v, a
    return y + v * tt, v, 0.0


def profile_extrema(y: float, v: float, a: float, segs: list[tuple[float, float]]) -> tuple[float, float]:
    """The lowest and highest position over a profile (the slope's roots inside each segment)."""
    lo = hi = y
    for d, jk in segs:
        # roots of v + a·τ + jk·τ²/2 in (0, d)
        cands = []
        if abs(jk) > 1e-15:
            disc = a * a - 2 * jk * v
            if disc >= 0:
                for sgn in (1, -1):
                    cands.append((-a + sgn * math.sqrt(disc)) / jk)
        elif abs(a) > 1e-15:
            cands.append(-v / a)
        for tau in cands:
            if 0 < tau < d:
                yy = y + v * tau + a * tau * tau / 2 + jk * tau ** 3 / 6
                lo, hi = min(lo, yy), max(hi, yy)
        y, v, a = y + v * d + a * d * d / 2 + jk * d ** 3 / 6, v + a * d + jk * d * d / 2, a + jk * d
        lo, hi = min(lo, y), max(hi, y)
    return lo, hi


def rises(st: "State", t: Tuning) -> bool:
    """Safe braking's predicate: the state rises or will rise (v > 0, or a braking fall whose
    curvature will carry it past rest: v + a²/(2j) > 0 with a > 0)."""
    return st.v > 1e-9 or (st.a > 1e-9 and st.v + st.a * st.a / (2 * t.j_max) > 1e-9)


def end_of(segs: list[tuple[float, float]], v: float, a: float) -> tuple[float, float]:
    """The displacement and duration of a profile from slope v and curvature a."""
    dur = sum(d for d, _ in segs)
    return profile_at(0.0, v, a, segs, dur)[0], dur


def root(f, lo: float, hi: float, flo: float, fhi: float, ftol: float) -> float:
    """The root of an increasing continuous f on [lo, hi], f(lo) < 0 < f(hi): the Illinois variant of regula falsi
    (a bracketing secant step, halving the stale end's value when one end repeats; a bisection step if the secant
    leaves the bracket). It never leaves the bracket, so it converges whatever the kinks of f (a slope change's
    profile switches shape where its peak curvature reaches a_max). Returns a point with |f| ≤ ftol, or the bracket's
    upper end once the bracket is a few ulps wide."""
    side = 0
    for _ in range(ROOT_STEPS):
        if hi - lo <= 4e-16 * max(1.0, abs(lo), abs(hi)):
            break
        # A secant step only where the ends' values differ (round 10: a bracket whose ends agree, which f(lo) < 0 < f(hi)
        # never gives, raised ZeroDivisionError under a mutant; it bisects instead, so the model reports, not raises).
        x = (lo * fhi - hi * flo) / (fhi - flo) if fhi != flo else (lo + hi) / 2
        if not lo < x < hi:
            x = (lo + hi) / 2
        fx = f(x)
        if abs(fx) <= ftol:
            return x
        if fx < 0:
            lo, flo = x, fx
            if side < 0:
                fhi /= 2
            side = -1
        else:
            hi, fhi = x, fx
            if side > 0:
                flo /= 2
            side = 1
    return hi


def landing(v: float, a: float, d: float, up: float, dn: float, t: Tuning) -> list[tuple[float, float]]:
    """Round 19: the landing, in closed form. From slope v and curvature a, a move of displacement d that ends at rest
    (slope 0, curvature 0), its slopes within [-dn, up] (the frame's rates, up, dn ≥ 0), under a_max and j_max:
    1. a slope change (slope_change) from (v, a) to a peak slope p in the direction the move still needs
       (g = d − x_s, x_s the time-optimal stop's own displacement), then 2. a cruise at p, then 3. the stop from p.
    With p = 0 the profile is the stop itself (x_s). The peak that lands exactly is a root of the displacement as a
    function of p, found on a bracket (`root`); a move longer than the profile at the rate cruises at the rate for the
    rest. The bracket:
    - beyond the unwound slope vu = v + a·|a|/(2·j_max) in the move's direction (p ≥ max(0, sgn·vu)), every slope
      change starts with jerk in that direction, so a larger peak gives a pointwise larger slope and the displacement
      is monotone (self-tested): the root is unique. That branch reaches every d past its start: from p = 0 when vu is
      not in the move's direction, else from p = sgn·vu, whose profile is the unwinding and the stop from vu (x_A);
    - only a d between x_s and x_A (the stop's and the unwind-then-stop's displacements, which differ only with a
      curvature carrying the slope onwards) needs a peak between 0 and vu, where slowing to the peak and then stopping
      pauses the curvature at 0 and the displacement is not monotone; there the root exists by continuity, and the
      root finder's fixed bracket makes it deterministic.
    From rest it is the time-optimal rest-to-rest S-curve. No input is refused: where the frame allows no motion in
    the direction needed (a rate of 0), it is the stop."""
    stop = slope_change(v, a, 0.0, t)
    x_s, _ = end_of(stop, v, a)
    g = d - x_s
    if abs(g) <= 1e-12 * max(1.0, abs(d)):
        return stop
    sgn = 1.0 if g > 0 else -1.0
    rate = up if sgn > 0 else dn
    if not rate > 0:
        return stop
    prof = lambda p, cruise=0.0: slope_change(v, a, sgn * p, t) + [(cruise, 0.0)] + slope_change(sgn * p, 0.0, 0.0, t)
    x_r, _ = end_of(prof(rate), v, a)
    if sgn * (d - x_r) >= 0:
        return prof(rate, (d - x_r) / (sgn * rate))
    f = lambda p: sgn * (end_of(prof(p), v, a)[0] - d)
    lo, hi, flo, fhi = 0.0, rate, -abs(g), sgn * (x_r - d)
    pu = sgn * (v + a * abs(a) / (2 * t.j_max))
    if 0.0 < pu < rate:
        fu = f(pu)
        if fu == 0.0:
            return prof(pu)
        lo, flo, hi, fhi = (pu, fu, hi, fhi) if fu < 0 else (lo, flo, pu, fu)
    return prof(root(f, lo, hi, flo, fhi, 1e-12 * max(1.0, abs(d))))


class Profile:
    """A closed-form trajectory: (duration, jerk) segments from (x0, v0, a0), then a constant slope. Positions and
    slopes are reported in a frame moving at `frame_v` relative to the one the profile is computed in (the meet is
    computed in the absolute frame and sampled in the line's). Interface for _sample: `duration` and `at_time`."""

    def __init__(self, x0: float, v0: float, a0: float, segs: list[tuple[float, float]], frame_v: float = 0.0):
        self.x0, self.v0, self.a0, self.segs, self.frame_v = x0, v0, a0, segs, frame_v
        self.duration = sum(d for d, _ in segs)

    def at_time(self, tt: float) -> tuple[float, float, float]:
        y, v, a = profile_at(self.x0, self.v0, self.a0, self.segs, tt)
        return y - self.frame_v * tt, v - self.frame_v, a


def stop_profile(v: float, a: float, t: Tuning, target: float = 0.0) -> Profile:
    """The chase and the brake (step 4, step 6): the closed-form slope change from (v, a) to a target slope (to rest,
    for the brake and step 4's hold), positions relative to the state's. It is the very profile safe braking and the
    floor check probe, under the rider's limits."""
    return Profile(0.0, v, a, slope_change(v, a, target, t))


def meet_profile(rel: float, v: float, a: float, fs: float, up: float, dn: float, t: Tuning) -> Profile | None:
    """The meet (step 5 above a rising line; step 6's meet below a falling one): at rest on the line. In the absolute
    frame it is the landing onto a rest point D away; the line moves at fs meanwhile, so the end lies on it iff
    h(D) = rel + D − fs·T(D) = 0 (rel: the command relative to the line now, T: the landing's duration). From above a
    rising line (rel > 0, fs > 0), h(x_s) > 0 when the stop alone ends above the line, h(−rel) = −fs·T < 0, and h
    is monotone between (a rest point further from the stop takes longer), so `root` finds the meet; if the stop
    alone reaches the line, it is the stop (the line passes the command at rest). Below a falling line (rel < 0,
    fs < 0) the mirror; there a stop that reaches the line is no meet (None: step 6 brakes). Sampled in the line's
    frame (positions relative to the line, slopes minus fs)."""
    stop = slope_change(v, a, 0.0, t)
    x_s, t_s = end_of(stop, v, a)
    h = lambda D, T: rel + D - fs * T
    above = rel > 0
    if (h(x_s, t_s) <= 0) if above else (h(x_s, t_s) >= 0):
        return Profile(rel, v, a, stop, fs) if above else None
    f = lambda D: h(D, end_of(landing(v, a, D, up, dn, t), v, a)[1])
    lo, hi = (-rel, x_s) if above else (x_s, -rel)
    D = root(f, lo, hi, f(lo), f(hi), 1e-12 * max(1.0, abs(rel)))
    if not above:   # at or below the line: the root's lower side (h ≤ 0), within the root finder's tolerance
        D -= 2e-12 * max(1.0, abs(rel))
    return Profile(rel, v, a, landing(v, a, D, up, dn, t), fs)


def _cut(old: State, new: State, name: str, exc: str) -> tuple[State, str]:
    """Apply a cut; it is named (an exception) only if it changes the state by more than floating
    point: a landing that ends 1e-9 W past the line is clamped, not cut."""
    material = abs(old.y - new.y) > 1e-6 or abs(old.v - new.v) > 1e-5 or abs(old.a - new.a) > 1e-4
    return new, (name if material else exc)


def stop_horizon(t: Tuning) -> int:
    """The longest stop, in ticks, plus one (round 19, fix round 2): a_max/j_max to unwind the curvature, then from the
    full falling rate, r↓/a_max + a_max/j_max. P9 judges a fall against the line within this many ticks of it (back or
    ahead), and safe braking below looks this far ahead for the line's floor."""
    return int(math.ceil((t.r_dn / t.a_max + 2 * t.a_max / t.j_max) / DT)) + 1


def floor_envelope(segs: list[Seg], k: int, m: float, h: int, lead: bool, t: "Tuning", with_end=False,
                   falling: bool = False):
    """Safe braking below's floor (round 19, fix round 2, the f712e falsifier): the lowest value the line takes from
    tick k over the next h ticks (stop_horizon: what P9 judges ahead), along the fall the command is in or aims at.
    - Fix round 1 looked only as far as the probed stop itself lasts. A lead's first state, or a command below a falling
      line, has a short stop that ends before the line comes down to it: the floor was the line in force, the state
      was refused and the command braked to rest. It then closed on the falling line at r↓ − |s| (at the defaults, a
      ramp at 0.95·r↓: 26 W above, 16.75 s off the line, against 9.9 W and 3.5 s in round 18; a jump up onto a ramp at
      0.99·r↓ at (20, ×1, 2): 20.75 s against 2.25 s).
    - Along the fall aimed at: in a lead (step 3) from the next piece, the one the command aims at, else from the
      piece in force, through the pieces that fall (a fall into a jump down goes on past it: the chase of a line beyond
      r↓ 2 ticks before a jump to 88 W lower, refused against the level before the jump, braked to rest and lagged
      above the line after it, P7). The window ends with the first piece that does not fall (the level the fall ends
      at), on its last tick before a jump (a held level is never left early for a jump: no lead into a jump). A later
      fall, past a held level, is not the fall aimed at (b1: 11.8 W under a flat 545 W line, 2 s before the next fall,
      at the defaults).
    - Round 10 (#813, the owner's ruling of 2026-12-14): from a line in force that falls, the window goes on across a
      vertex into a steeper fall or a jump down, with no lead timing: the command moves at the line's slope there and
      cannot be at rest at the vertex, so ending the window at it braked a command on the line into a lag above the
      fall that follows (7 of 15 175 plans, up to 9.5 W past tier a's reference). P9's envelope already reaches those
      values. Only for a falling state (`falling`): a command below that line and rising to it can be at rest there, and
      a window across a jump down far ahead aimed its floor's landing at the level after it and braked it to rest above
      the fall (all 166#3262, 1.34 W past tier b's reference)."""
    end = k + h
    i = 0
    while i + 1 < len(segs) and segs[i + 1].k0 <= end:
        cur, nxt = segs[i], segs[i + 1]
        v = nxt.k0
        if not nxt.joined:
            if clamp(nxt.r0, m) < clamp(cur.at(v), m) and not (cur.s < 0 and falling):
                end = v - 1                              # a jump down from a level or a rise: never led into, the window
                break                                    # ends before it
        elif nxt.s < cur.s and not (cur.s < 0 and falling):            # the slope falls: the window crosses only once its lead may run
            ds = cur.s - nxt.s
            sd = ds / t.a_max + t.a_max / t.j_max
            led = (i == 0 and lead) or (-t.r_dn < nxt.s < t.r_up and (v - k) * DT <= sd / 2 + DT + 1e-9)
            if not led:
                end = v
                break
        i += 1
    floor = min(line_at(segs, kk, m) for kk in range(k, max(end, k) + 1))
    return (floor, i) if with_end else floor      # i: the last piece the window runs along


def fall_piece(segs: list[Seg], k: int, m: float, h: int, t: "Tuning"):
    """The first piece that falls within the rates (−r↓ < s < 0, above 0 W) the line runs into from tick k within h
    ticks, through joined vertices (a jump ends the search), else None: the fall step 6's fallbacks follow (fix round
    3). Not gated by the lead's timing: they never fall under the floor (floor_envelope, gated) whatever its slope."""
    end = k + h
    for i, cur in enumerate(segs):
        if cur.k0 > end or (i > 0 and not cur.joined):
            break
        if cur.k0 + cur.n > k and -t.r_dn < cur.s < 0 and clamp(cur.at(max(k, cur.k0)), m) > 0.0:
            return cur
    return None


class Easer:
    """crank's easer (round 19): the target frame, the limits, the closed-form trajectories and the cuts X2-X4.

    A trajectory is computed when its input changes (a new frame, new limits, a cut, an engagement) and is otherwise
    sampled tick by tick (step 7): re-planning from a sampled state each tick would make the command depend on
    sampling, and the trajectory in force is the one the probes vouched for. Every trajectory is closed form, under
    the rider's limits, so it is never refused: the only hold (X5) is the input layer's, while an input is not a
    number."""

    def __init__(self, t: Tuning):
        self.t = t
        self.k = 0
        self.wasteful = 0          # calculations on an unchanged input (step 7 says: none)
        self.traj = stop_profile(0.0, 0.0, t)
        self.held = False          # X5 on the current tick: the input is not a number, the stop then a hold
        self.invalid = 0           # ticks whose plan, cap or state was not a number (the input layer's fault)
        self.plan_invalid = False  # the target ahead is not a number before the clamp (set by the caller each tick)
        self.y_ok = 0.0            # the last command sent, for a state that is not a number (round 15)
        self.meet = False          # the trajectory in force meets the line at rest (step 5, step 6)
        self.meet_fs = 0.0
        self.frame = None          # the step's frame (c, slope, lead), for safe braking's meet from below
        self.prev_piece = None
        self.lead_id = None        # the vertex the lead in force leads into (round 18, fix round 1)
        self.key = None
        self.elapsed = 0.0
        self.base = 0.0
        self.recalcs = 0
        self.chasing = False
        self.braking = False
        self.fb = None             # the fallback the state the next step starts from was accepted on (_fallbacks' params)
        self.brake_fb = None       # the fallback the brake in force follows
        self.brake_piece = None    # the piece in force when it began (start tick, slope)
        self.piece_now = None      # the piece in force for the current step
        self.m_given = self.m_ok = math.inf   # the cap given on the last tick, and the last one that was a number >= 0
        self._env, self._env_key = None, None   # P9's envelope of that line (_envelope)

    def _plan(self, st: State, rel: float, fs: float, vmax: float, vmin: float, vel_target, meet: bool = False):
        """The trajectory for a new input, in closed form: the chase or the brake (a velocity target: positions from the
        state's), the meet (at rest on the line), or the landing onto the line in its frame (rel: the state's position
        relative to the line, fs its slope, [vmin, vmax] the frame's slope limits)."""
        t = self.t
        if vel_target is not None:
            self.traj = stop_profile(st.v, st.a, t, vel_target)
        elif meet:
            self.traj = meet_profile(rel, st.v, st.a, fs, vmax, -vmin, t)
        else:
            self.traj = Profile(rel, st.v - fs, st.a, landing(st.v - fs, st.a, -rel, vmax - fs, fs - vmin, t))

    def _sample(self, vel_mode: bool):
        dur, tt = self.traj.duration, self.elapsed
        if tt >= dur:
            p, v, a = self.traj.at_time(dur)
            if vel_mode:
                return p + v * (tt - dur), v, 0.0
            if self.meet:   # met at rest: it holds (the line moves on, -fs in its frame)
                return p - self.meet_fs * (tt - dur), -self.meet_fs, 0.0
            return p, v, 0.0
        return self.traj.at_time(tt)

    def _at_cap(self, st: State, m: float, line: float) -> State:
        """X3 before the step (round 15, f625j): the command steps down to M and keeps its falling slope only
        as far as it can still stop at or above the line there (closed form), so it never undershoots: a cap
        of 20 W under a command falling at 100 W/s kept the slope at M, fell to 0 W (X4) and climbed back."""
        floor = min(line, m)
        ok = lambda v, a: profile_extrema(m, v, a, slope_change(v, a, 0.0, self.t))[0] >= floor - 1e-9
        v, a = min(st.v, 0.0), min(st.a, 0.0)
        if ok(v, a):
            return State(m, v, a)
        lo, hi = v, 0.0                       # the stop from rest stays at M
        for _ in range(60):
            mid = (lo + hi) / 2
            lo, hi = (lo, mid) if ok(mid, 0.0) else (mid, hi)
        return State(m, hi, 0.0)

    def _stop(self, st: State) -> State:
        """X5's step (the input is not a number): one tick of the closed-form time-optimal stop from the state
        (jerk-limited, within a_max and j_max), and at rest a hold."""
        return State(*profile_at(st.y, st.v, st.a, slope_change(st.v, st.a, 0.0, self.t), DT))

    def _fallbacks(self, st: State, k: int, segs: list[Seg], m: float, lead: bool) -> list:
        """Step 6's fallbacks from `st` (the state at tick k), fix round 3, in order of preference: what the command
        does if its next step is refused. A step is taken if one of them is safe (_safe), and the brake follows the
        first safe one. Each is a closed form, identified by its params: None, the stop to rest; ("floor", F, s), the
        landing at rest on the floor F with slopes no steeper than the fall's s (it changes slope towards the falling
        line's, follows it, and lands on the floor, never under it); ("line", c, s, k0, e), the landing onto the falling
        line c + s·k·Δt in its frame, never faster upwards than the state already moves (it meets the line from below
        and moves with it; k0 and e are that piece's first and last ticks).
        - No fall within the rates ahead within the stop's horizon (fall_piece): the stop.
        - A state that rises, the floor's window running along that fall (its lead may run, or it is in force): the
          landing onto it, else the stop. The stop alone, from a rise into a fall, ends where the line has fallen past
          it, above it (f712f: 48.5 W above for 10.5 s at (50, ×1, 2)); changing slope to the fall's alone ended
          parallel above it (23.9 W there).
        - Otherwise the landing on the floor along the fall (the stop where the floor is not below the stop's own rest
          point), else the stop."""
        t = self.t
        if not segs:
            return [None]
        h = stop_horizon(t)
        q = fall_piece(segs, k, m, h, t)
        if q is None:
            return [None]
        if rises(st, t):
            _, last = floor_envelope(segs, k, m, h, lead, t, with_end=True, falling=st.v < -1e-9)
            corner = segs[0].s > 0 and len(segs) > 1 and q is segs[1] and segs[1].joined
            if corner or any(q is segs[i] for i in range(min(last, len(segs) - 1) + 1)):
                return [("line", q.r0 - q.s * q.k0 * DT, q.s, q.k0, q.k0 + q.n - 1),
                        ("floor", max(self._floor(st, k, segs, m, lead), 0.0), q.s), None]
        return [("floor", max(self._floor(st, k, segs, m, lead), 0.0), q.s), None]

    @staticmethod
    def _live(params, segs: list[Seg]):
        """A fallback as it stands against the line known now (fix round 4): a landing onto a falling line whose piece is
        no longer in the line (an event changed it: a cap drop clamps it, an offset scales it) is the stop."""
        if params is None or params[0] != "line":
            return params
        _, c, s_b, k0, k1 = params
        if not segs or k1 < segs[0].k0:
            return params                    # its piece has ended (the pieces known start later): not changed by an event
        live = any(q.k0 == k0 and collinear(q.s, s_b) and abs(q.r0 - q.s * q.k0 * DT - c) <= VALUE_TOL for q in segs)
        return params if live else None

    def _fallback_traj(self, st: State, k: int, params):
        """The fallback's trajectory from `st` at tick k: (profile, base), positions base + the profile's."""
        t = self.t
        stop = slope_change(st.v, st.a, 0.0, t)
        if params is None:
            return Profile(0.0, st.v, st.a, stop), st.y
        if params[0] == "line":
            _, c, s_b, _, _ = params
            line_k = c + s_b * k * DT
            rel, u = st.y - line_k, st.v - s_b
            # Never faster upwards than the state already moves once its curvature is unwound (the lead's cap; below
            # that, the landing from a state past its cap lies on the root finder's non-monotone branch).
            vu = st.v + st.a * abs(st.a) / (2 * t.j_max)
            up = min(max(st.v, vu, 0.0), t.r_up) - s_b
            return Profile(rel, u, st.a, landing(u, st.a, -rel, up, s_b + t.r_dn, t), -s_b), line_k
        _, floor, s_b = params
        d = floor - st.y
        if d < end_of(stop, st.v, st.a)[0] - 1e-9:
            return Profile(0.0, st.v, st.a, landing(st.v, st.a, d, max(t.r_up, st.v), -s_b, t)), st.y
        return Profile(0.0, st.v, st.a, stop), st.y

    def _rise_ok(self, st: State, k: int, segs: list[Seg], m: float, params) -> bool:
        """Safe braking above: True if the fallback `params` from `st` (the state at tick k) stays at or below the plan
        line known ahead, tick by tick: each step of it that rises (X2's: it ends higher, or still rising; fix round 2:
        once it falls or is at rest, a line falling past it is a lag, P10, not a rise above the plan), and every step of
        a landing onto a falling line while that line is in force (it meets the line, never passes above it)."""
        prof, base = self._fallback_traj(st, k, params)
        dur = prof.duration
        whole = params is not None and params[0] == "line"
        q_end = params[4] if whole else -1
        # Onto a line: judged until it has met the line and the line is that piece (from there it is the line itself,
        # up to the piece's end).
        if whole:
            first = sum(d for d, _ in prof.segs[:3])
            n = max(int(math.ceil(min(dur, max(first, (q_end - k) * DT)) / DT)), params[3] - k) + 1
        else:
            n = int(math.ceil(dur / DT))
        y_prev = st.y
        for i in range(1, n + 1):
            p, v, _ = prof.at_time(i * DT if whole else min(i * DT, dur))   # onto a line: then moving with it
            y = base + p
            # The line may be passed by at most EPS/2, strictly inside X2's EPS, so a braking path that is accepted can
            # never be cut; the cap only by ROUND_SNAP, what step 8 snaps.
            rising = y > y_prev + 1e-7 or v > 1e-9
            # A rising step within ε/2 (inside X2's ε); a falling step of the landing onto the falling line within ε
            # (P10's: a lag, not a rise; at a cap's clamp corner the landing passed 0.38 W above the line).
            if ((rising and y > min(line_at(segs, k + i, m) + EPS / 2, m + ROUND_SNAP))
                    or (k + i <= q_end and y > min(line_at(segs, k + i, m) + EPS, m + ROUND_SNAP))):
                return False
            y_prev = y
        return True

    def _below_ok(self, st: State, k: int, segs: list[Seg], m: float, lead: bool, params) -> bool:
        """Safe braking below (round 19, fix rounds 1 and 2; the mirror of _rise_ok): True if the fallback `params` from
        `st` (the state at tick k, closed form) stays at or above 0 W, and every fall of it ends at or above the floor
        less ε/2. The floor is the line's lower envelope over the stop's horizon, along the line the command is aiming
        at (floor_envelope), or the state itself where that is lower (a command below the line, rising to it, is not
        under the plan by its own stop's dip back to where it was). A falling command may lead below the line in force
        into the fall it aims at, never below the level that fall reaches before it could be at rest: the f712d
        falsifier's short falls (a lead onto a 1-tick ramp's falling line, which the command could not leave in time:
        63.5 W under a flat line at the defaults, 500 W at (50, ×3, 4)). ε/2 is strictly inside the check's ε (P9)."""
        if params is not None and params[0] == "line":
            # The landing onto the falling line is followed until it no longer rises and its piece is in force (the
            # brake ends there); from there the state's own fallback, the floor's landing, is held to the floor (a 2-tick
            # fall: the landing onto its line went on 2 W under the level the fall ended at, P9). Round 9: fix round 3
            # also held each of its falling ticks before there to the floor; with the rest in place that changed 27 of
            # 6 000 traces, mostly for the better without it, and no property (P9 holds either way).
            prof, base = self._fallback_traj(st, k, params)
            first = sum(d for d, _ in prof.segs[:3])
            q_end = params[4]
            n_up = max(int(math.ceil(min(prof.duration, max(first, (q_end - k) * DT)) / DT)), params[3] + 1 - k)
            for i in range(1, n_up + 2):
                p, v, a = prof.at_time(i * DT)
                nxt = State(base + p, v, a)
                if v <= 1e-9 and not rises(nxt, self.t) and k + i > params[3]:
                    return self._below_ok(nxt, k + i, segs, m, lead,
                                          ("floor", max(self._floor(nxt, k + i, segs, m, lead), 0.0), params[2]))
            return False                      # still rising past its piece: no bound found, no fallback
        traj, base = self._fallback_traj(st, k, params)
        prof = traj.segs
        lo, hi = profile_extrema(st.y, st.v, st.a, prof)
        if lo < -1e-9:
            return False
        if params is not None and segs:
            # The floor's landing may last longer than a stop (the stop horizon H): each tick of its fall is held to the
            # line's lower envelope known ahead within H of it, as P9 judges it (a landing on a rising line's value at
            # its start arrived after P9's window had moved past it: 6.25 W under a fall's level at (50, x1, 2)).
            # Within H of its start, the window holds tick k, so the floor (at or above every tick's envelope) bounds it;
            # past H each tick is judged on its own window (a running minimum).
            h = stop_horizon(self.t)
            n = int(math.ceil(traj.duration / DT))
            if n > h:
                env = self._envelope(segs, m, k, h)
                a0, a1 = k + h + 1 - env[0], k + n - env[0]
                rest = base + traj.at_time(traj.duration)[0]
                if rest < env[1](a0, a1) - EPS / 2:
                    # Past the known line's end plus H the envelope is its last value: the rest point holds it there.
                    n_known = min(n, segs[-1].k0 + segs[-1].n + 2 * h - k)
                    if n_known < n and rest < env[2][-1] - EPS / 2:
                        return False
                    y_prev = base + traj.at_time(h * DT)[0]
                    for i in range(h + 1, n_known + 1):
                        y = base + traj.at_time(i * DT)[0]
                        if y < y_prev - 1e-9 and y < env[2][min(k + i - env[0], len(env[2]) - 1)] - EPS / 2:
                            return False
                        y_prev = y
        dur = sum(d for d, _ in prof)
        y_end = profile_at(st.y, st.v, st.a, prof, dur)[0]
        # Its falls: from the state down to its lowest point (a falling state), and from its peak down to its rest
        # point (a rising state whose curvature carries it past rest into a fall: v > 0, a < 0, v + a·|a|/(2j) < 0; the
        # ramp pair 75 → −37 W/s at (50, ×1, 4) dipped 10 W under the level its fall ended at, from a rise braking into
        # a lead). One that never falls has nothing to bound; a fall's bottom must stay at or above the floor.
        bottoms = ([lo] if lo < st.y - 1e-9 else []) + ([y_end] if y_end < hi - 1e-9 else [])
        if not bottoms or not segs:
            return True
        return min(bottoms) >= self._floor(st, k, segs, m, lead) - EPS / 2

    def _safe(self, st: State, k: int, segs: list[Seg], m: float, rising: bool):
        """Safe braking (step 6) on the candidate `st` at tick k: (rise_bad, floor_bad, params). A step that rises (or
        ends higher) may not end above the line, nor the cap past ROUND_SNAP; it is taken if one of its fallbacks
        passes both _rise_ok (rising steps only) and _below_ok, and params is the first that does (the one the brake
        follows). rise_bad: no fallback passes _rise_ok (or the step ends above the line); floor_bad: one does, none
        below as well."""
        lead = self.frame is not None and self.frame[2]
        if rising and st.y > min(line_at(segs, k, m) + EPS / 2, m + ROUND_SNAP):
            return True, False, None
        rise_any = line_above = False
        for params in self._fallbacks(st, k, segs, m, lead):
            if line_above and (params is None or params[0] == "floor"):
                # The landing onto the falling line would pass above it: the floor's landing (parallel to the fall, the
                # lag closing at r↓ − |s|) does not stand in for it; only where it fails below (a fall that ends sooner
                # than the landing could stop above its level) does it.
                continue
            if rising and not self._rise_ok(st, k, segs, m, params):
                # Above the falling line (fix round 4): neither the floor's landing nor the stop stands in for it, where
                # the state itself was accepted on that landing, so the brake follows it: otherwise the brake is the
                # stop anyway, and refusing the step only stops sooner (after a jump down onto a fall not seen before;
                # P10's tier b: 73 W above at (23, x4, 3.75) with the stop barred; a command 500 W under a slow fall
                # crawled up in pulses for 40 s, D5).
                line_above = line_above or (params is not None and params[0] == "line"
                                            and self.fb is not None and self.fb[0] == "line"
                                            and self.fb[3] == params[3])
                continue
            rise_any = True
            if self._below_ok(st, k, segs, m, lead, params):
                return False, False, params
        return (not rise_any), rise_any, None

    def _brake_ok(self, st: State, k: int, segs: list[Seg], m: float) -> bool:
        """True if a rising candidate `st` at tick k is safe above (step 6): some fallback of it stays at or below the
        plan line known ahead."""
        if st.y > min(line_at(segs, k, m) + EPS / 2, m + ROUND_SNAP):
            return False
        lead = self.frame is not None and self.frame[2]
        return any(self._rise_ok(st, k, segs, m, p) for p in self._fallbacks(st, k, segs, m, lead))

    def _envelope(self, segs: list[Seg], m: float, k: int, h: int):
        """P9's envelope of the line in force (its pieces and cap): for every tick a from k + H + 1 on, the line's lowest
        value within H of it (ticks the line known at tick k holds), as (first tick, range maximum, values). Built once
        per line, as a sparse table, so the floor's landing reads the largest envelope over its ticks at once."""
        key = (segs[-1], m)
        if self._env_key is not None and self._env_key[0] is key[0] and self._env_key[1] == m and \
                k + h + 1 >= self._env[0]:
            return self._env
        start = k + h + 1
        last = segs[-1].k0 + segs[-1].n + 2 * h + 1
        vals = [line_at(segs, a, m) for a in range(start - h, last + h + 1)]
        win: deque = deque()
        env = []
        for idx in range(len(vals)):
            while win and vals[win[-1]] >= vals[idx]:
                win.pop()
            win.append(idx)
            if idx >= 2 * h:
                while win[0] < idx - 2 * h:
                    win.popleft()
                env.append(vals[win[0]])
        table = [env]
        while (1 << len(table)) <= len(env):
            prev, w = table[-1], 1 << (len(table) - 1)
            table.append([max(prev[i], prev[i + w]) for i in range(len(prev) - w)])
        n_env = len(env)

        def range_max(lo, hi):
            lo, hi = max(lo, 0), min(hi, n_env - 1)
            if hi < lo:
                return -math.inf
            p = (hi - lo + 1).bit_length() - 1
            return max(table[p][lo], table[p][hi - (1 << p) + 1])
        self._env, self._env_key = (start, range_max, env), key
        return self._env

    def _floor(self, st: State, k: int, segs: list[Seg], m: float, lead: bool) -> float:
        """The floor safe braking below holds a state's fallback to (see _below_ok)."""
        h = stop_horizon(self.t)
        floor = floor_envelope(segs, k, m, h, lead, self.t, falling=st.v < -1e-9)
        if st.y < floor - EPS / 2 or st.y > line_at(segs, k, m) + EPS:
            # Not leaving the line early, so judged as P9 judges, against everything the line reaches within H:
            # - already under the floor (the line jumped up past the command, or an engagement or a cut left it below).
            #   Held to the aimed floor, a command falling 70 W under a held level with a fall 2 s on could not fall at
            #   all, braked to rest and lagged above that fall (P7);
            # - above the line in force, landing on it from above (a downward step, a jump, a lag): held to the aimed
            #   floor, a command 70 W above a fall that ends in a short rise before a jump down was braked by a stop
            #   0.4 W under that V's bottom, and lagged above the fall after the jump (P7).
            floor = min(line_at(segs, kk, m) for kk in range(k, k + h + 1))
        return floor

    def step(self, st: State, k: int, segs: list[Seg], m: float, cut_before: bool) -> tuple[State, str]:
        """The command for tick k from the state at tick k - 1."""
        t = self.t
        self.k = k
        exc = ""
        # m is the cap in force from the input layer (run(), round 16): the last valid cap, a number >= 0 or +inf.
        # It applies on every tick, whatever else is a fault (round 15, f625j: a cap drop during a NaN offset was
        # never applied, 62.5 s above M). An invalid cap is the input layer's fault (plan_invalid). One given here that
        # is not a number >= 0 breaks the input layer's contract (round 10: it raised AssertionError): the easer keeps
        # the last cap it was given that is, holds (X5), and records what it was given, which the check reports.
        self.m_given = m
        if not m >= 0.0:
            m, self.plan_invalid = self.m_ok, True
        self.m_ok = m
        # A state that is not a number (a NaN or ±inf origin, engagement, initial value or slope; round 15) is
        # replaced, at rest: its value if that is a number, else the last command sent (0 W before the first).
        state_ok = math.isfinite(st.y) and math.isfinite(st.v) and math.isfinite(st.a)
        if not state_ok:
            st = State(min(max(st.y if math.isfinite(st.y) else self.y_ok, 0.0), m), 0.0, 0.0)
        # A plan, cap or state that is not a number (NaN, ±inf in the line; round 14, f625i) is the input layer's fault,
        # not a plan: X5, the closed-form stop, then a hold, the status raised on every such tick, the cuts against the
        # cap in force. Normal planning resumes on the first valid tick.
        if (self.plan_invalid or not state_ok
                or any(not (math.isfinite(q.r0) and math.isfinite(q.s)) for q in segs)):
            self.invalid += 1
            self.held = True
            self.key, self.braking, self.chasing, self.prev_piece = None, False, False, None
            # The cuts against the cap in force, and X2 against the last line known (its pieces finite: an offset or a
            # cap not a number leaves the line of the last valid ones), so an unforeseeable drop on the same tick
            # stops a rise as it does outside X5 (D3). A line not a number gives no X2: nothing to compare with.
            known = bool(segs) and all(math.isfinite(q.r0) and math.isfinite(q.s) for q in segs)
            r_k = clamp(segs[0].at(k), m) if known else math.inf
            return self._after(st, self._stop(st), k, segs if known else [], m, r_k, "X5", brake=True)
        self.held = False
        # The step from tick k-1 to tick k belongs to the piece in force over that interval: at a
        # vertex on tick k (the line continuous there), that is still the previous piece. The new
        # piece takes over from the next step (the backward-slope convention of the line on the
        # tick grid). Extending the new piece back a tick would put the command "ahead" of it.
        in_force = segs[0]
        if (segs[0].k0 == k and segs[0].joined and self.prev_piece is not None and not cut_before
                and abs(self.prev_piece.at(k) - segs[0].r0) < 1e-9):   # a kink, not where the clamp starts
            segs = [self.prev_piece] + segs
        self.prev_piece = in_force
        if st.y > m:                                     # X3: the cap is never eased
            st, exc = _cut(st, self._at_cap(st, m, clamp(segs[0].at(k), m)), "X3", exc)
        cur = segs[0]
        r_k = clamp(cur.at(k), m)
        s_cur = cur.s
        within = lambda s: -t.r_dn <= s <= t.r_up
        # Step 4: a line strictly within the rates is landed on; a line at or beyond a rate cannot be caught after an
        # eased start (that would need a slope beyond the rate), so it is chased.
        track = lambda q: -t.r_dn < q.s < t.r_up
        # The frame: the line in force at tick k (c + fs·k·Δt).
        fs = s_cur
        c = r_k - fs * k * DT
        vmax, vmin = t.r_up, -t.r_dn
        # Lead into a vertex where the slope falls (a rising ramp's end, a falling ramp's start):
        # from the tick the S-curve to the next slope needs, aim at the next line with the velocity
        # capped at the current line's, so the command brakes into the vertex below the line.
        if len(segs) > 1:
            nxt = segs[1]
            nv = clamp(nxt.r0, m)
            # Identified by the lines themselves, not by where a piece's list starts: a split of one slope must not look
            # like a new lead. The lead is identified by its vertex (lead_id, kept beside the key); the key itself is the
            # frame, the input (round 18).
            lead_key = ("lead", nxt.k0, nxt.r0, nxt.s)
            # Lead at a vertex that ends or reverses a rise, or ends a fall without starting a rise;
            # never at one that starts or steepens a rise (that would raise the load before the plan).
            # Where the slope falls, the next line extended back lies above the current one, and the
            # velocity is capped at the current slope: the lead starts only from on the current line
            # (tick k-1's state against tick k-1's line, within EPS). From above it would raise the
            # command above the plan; from below the cap would hold it back from the line. A fall's
            # end aims below the current line: no condition.
            off = st.y - (r_k - s_cur * DT)
            leads = (nxt.joined and track(nxt)
                     and ((nxt.s < s_cur and (abs(off) <= EPS or (off > 0 and s_cur <= 0)
                                              or (off < 0 and s_cur >= t.r_up)))
                          or (s_cur < 0 and s_cur < nxt.s <= 0)))
            cap_v = lambda: ((min(t.r_up, s_cur), -t.r_dn) if nxt.s < s_cur else (t.r_up, max(-t.r_dn, s_cur)))
            if (self.key is not None and self.key[0][0] == "frame" and self.lead_id is not None
                    and same_key(self.lead_id, lead_key)):
                # A lead continues into its own vertex, under the limits it started with (fix round 3: from a line
                # beyond the rates it started and was dropped on its next tick, 2 W under the line it could not follow).
                fs, c = nxt.s, nv - nxt.s * nxt.k0 * DT
                vmax, vmin = cap_v() if within(s_cur) else (t.r_up, -t.r_dn)
            elif leads:
                # From the tick the S-curve to the next slope needs (half of it, plus one tick): not
                # earlier, or a command still catching up the current line would be held back by the
                # velocity cap; not later, or it would overshoot the vertex. The S-curve's duration is
                # closed form.
                s_dur = sum(d for d, _ in slope_change(st.v, st.a, nxt.s, t))
                # Timed from the corner itself (fix round 2): where the next line meets the line in force. At a plan's
                # vertex that is the next piece's first tick; where a falling ramp leaves a cap's clamp it lies up to a
                # tick before it (the clamped line's first tick under M), and a lead timed from that tick started a
                # tick late: near the rate it then closed at r↓ − |ŝ| (12 W above 2.75 s on at (15, ×4, 1)).
                corner = nxt.k0 + (clamp(cur.at(nxt.k0), m) - nv) / ((nxt.s - s_cur) * DT) if nxt.s != s_cur else nxt.k0
                if (min(corner, nxt.k0) - (k - 1)) * DT <= s_dur / 2 + DT + 1e-9:   # ties lead, whatever the floats
                    fs, c = nxt.s, nv - nxt.s * nxt.k0 * DT
                    vmax, vmin = cap_v() if within(s_cur) else (t.r_up, -t.r_dn)
        lead = fs != s_cur or c != r_k - s_cur * k * DT
        tracked = track(segs[1]) if lead else track(cur)   # the piece whose line is the frame
        self.piece_now = (cur.k0, cur.s)
        if self.braking and lead and self.lead_id is None:
            # A lead (step 3) becomes due while the brake is in force (fix round 3, restored in fix round 4): the lead is
            # the plan into the fall the brake stands in for, so planning resumes, its first step probed as any other
            # (f712g: the brake rode on along a 2-tick fall's landing past the lead into a fall that eases, 9.38 W above
            # it at (30, x2, 2.75), against 5.92 W at 9fc7d70e).
            self.braking = False
        if self.braking and self.brake_piece is not None and self.brake_piece != self.piece_now:
            # The next piece is in force (fix round 3): the brake was for the line before it, planning resumes (the
            # brake rode above a fall it had braked for before it began).
            self.braking = False
        if self.braking and self._live(self.brake_fb, segs) is None and self.brake_fb is not None:
            # A brake onto a falling line no longer in the plan (fix round 4: a cap drop clamped it; the brake stalled at
            # rest 10 W under the cap's level for 8 s, P4; a skip rebuilt it, fix round 3's seed 1005 plan 4020, P4) is
            # the stop from here.
            self.brake_fb = None
        self.fb = self._live(self.fb, segs)
        fb_id = lambda q: None if q is None else ((q[0], q[2]) if q[0] == "floor" else (q[0], q[1], q[2]))
        if (self.braking and self.fb is not None and fb_id(self.fb) != fb_id(self.brake_fb)
                and not (self.brake_fb is not None and self.brake_fb[0] == "line" and self.fb[0] != "line"
                         and k <= self.brake_fb[3])):
            # The brake's sample has a safe fallback of another kind or line (fix round 3: a planned jump onto a steeper
            # fall; the brake went on along the floor's landing at the slope before it, 0.8 W past P10's bound): the
            # brake follows that one from here.
            self.brake_fb = self.fb
        brake = self.braking
        line = lambda kk: c + fs * kk * DT
        meet = False
        self.frame = (c, fs, lead)
        if brake:
            vel_target = 0.0
        elif tracked and fs > 0 and st.y - line(k) > EPS:
            # Above a rising line (round 14, f625i): the command comes down to it at the descent rate and
            # meets it at rest (on the line, zero slope there), so it never rises above the plan (P5); from
            # on the line, the next tick tracks it from below. Rounds 1-13 held and let the line come up:
            # after a -50 % offset onto a 0.17 W/s ramp it held 151 W high for 280 s.
            vel_target = None
            meet = True
        elif tracked:
            vel_target = None
        else:
            # A line at or beyond the rider's rate: chase it at the full rate, never away from it.
            # The gap is to where the line is now (tick k), not to the line extended back a tick.
            gap = line(k) - st.y
            # On the line (within EPS) counts as behind it: the command chases, it does not hold.
            vel_target = t.r_up if (gap > -EPS and fs > 0) else (-t.r_dn if (gap < EPS and fs < 0) else 0.0)
        if brake:
            vmax, vmin = t.r_up, -t.r_dn
        key = ((("brake", self.brake_fb) if brake else
                ("meet", c, fs) if meet else
                ("frame", c, fs)),
               vmax, vmin, vel_target, m)
        # The key is the frame, the input itself (round 18, fix round 1): the lead's frame is the next line's, so when
        # that line takes over with the same limits nothing changes and nothing is calculated. The lead's vertex is kept
        # apart in lead_id, so a lead continues only into its own vertex (a flat line equal to the next one is not a lead).
        lead_id = ("lead", segs[1].k0, segs[1].r0, segs[1].s) if (lead and not brake and not meet) else None
        unchanged = same_key(key, self.key) and not exc and not cut_before
        if not same_key(key, self.key) or exc or cut_before:
            self.recalcs += 1
            self.wasteful += unchanged
            if vel_target is None:
                self._plan(st, st.y - line(k - 1), fs, vmax, vmin, None, meet)
            elif brake:
                self.traj, self.base = self._fallback_traj(st, k - 1, self.brake_fb)
            else:
                self._plan(st, 0.0, 0.0, t.r_up, -t.r_dn, vel_target)
                self.base = st.y
            self.key, self.elapsed, self.meet, self.meet_fs = key, DT, meet, fs
        else:
            self.elapsed += DT
        self.lead_id = lead_id
        self.chasing = vel_target is not None
        p, v, a = self._sample(vel_target is not None)
        nst = State(line(k) + p, v + fs, a) if vel_target is None else State(self.base + p, v, a)
        return self._after(st, nst, k, segs, m, r_k, exc, brake)

    def _after(self, st: State, nst: State, k: int, segs: list[Seg], m: float, r_k: float, exc: str,
               brake: bool) -> tuple[State, str]:
        """Steps 6 and 8: safe braking, then the cuts."""
        t = self.t
        # Safe braking: a step is taken only if one of its fallbacks (_fallbacks: the stop, or a landing along the fall
        # ahead) stays at or below the plan line known ahead while it rises (a step that rises or will rise: v > 0, or a
        # braking fall whose curvature will carry it past rest) and at or above the floor and 0 W while it falls.
        # Otherwise the command follows the fallback the state it starts from was accepted on.
        lead = self.frame is not None and self.frame[2]
        fb_st = self.fb
        rise_bad = floor_bad = False
        fb_nst = None
        # A step that rises, or ends higher (X2's own test: from a state still rising, a plan whose curvature unwinds
        # ends a tick higher while its slope turns negative; fix round 4, the f712g falsifier: probed as falling, then
        # cut by X2 with no event, 80 W/s³ against j_max 20), is taken only if safe braking accepts it. Round 10: the
        # step family's 8-tick steps need it too (65 plans cut by X2 with no event without it, pinned).
        if not brake:
            rise_bad, floor_bad, fb_nst = self._safe(nst, k, segs, m, rises(nst, t) or nst.y > st.y + 1e-7)
        if rise_bad or floor_bad:
            # The brake: the fallback from st, the profile the probe accepted st on (its own tick's probe), under
            # the same limits: the stop, or a landing along the fall (fix round 3).
            if fb_st is not None and fb_st[0] == "floor" and segs and not rises(st, t):
                # A falling state's landing on the floor is never under the line's floor now (the line jumped up
                # since it was probed: it fell 70 W under the new line); where the state is already under that floor,
                # the landing is the stop, which eases out of the fall (P1), as for any state under the line's floor.
                # A rising state's is the one probed (raised, it could be a stop that rises past the line: X2).
                fb_st = ("floor", max(fb_st[1], self._floor(st, k - 1, segs, m, lead)), fb_st[2])
            self.brake_fb = fb_st
            self.brake_piece = self.piece_now
            self.traj, self.base = self._fallback_traj(st, k - 1, fb_st)
            self.braking, self.meet = True, False
            self.elapsed = DT
            self.key = (("brake", fb_st), t.r_up, -t.r_dn, 0.0, m)
            self.chasing = True
            p, v, a = self._sample(True)
            nst = State(self.base + p, v, a)
        if brake or self.braking:
            # A brake's sample: its own fallback where one is safe (against the line as it is now: a fall that steepens
            # after the one the brake landed on), else the brake's (followed on, it was probed whole). With no line known
            # (X5 with a line not a number) there is nothing to probe against (round 10: it raised IndexError).
            rb, fl, fresh = self._safe(nst, k, segs, m, rises(nst, t)) if segs else (False, False, None)
            fb_nst = fresh if not (rb or fl) else self.brake_fb
        # A brake onto a falling line goes on through rest until that line's piece is in force (fix round 4: ended at
        # rest, the command lagged 6 W above a fall at (5, x4, 4)); from there, as any brake (followed on through rest
        # past its piece, it dived along the line extended at -108 W/s to 0 W, X4).
        if (self.braking and (self.brake_fb is None or self.brake_fb[0] != "line" or k > self.brake_fb[3])
                and (abs(nst.v) <= 1e-9 or (self.brake_fb is not None and nst.v <= 1e-9 and not rises(nst, t)))):
            # The brake ends at rest, or, a landing along the fall, once it no longer rises (fix round 3): planning
            # resumes.
            self.braking = False
            self.key = None if self.traj.duration > self.elapsed + 1e-9 else self.key
        # X2 again: a step that would rise and end above the line stops instead.
        if nst.y > r_k + EPS and (nst.v > 1e-9 or nst.y > st.y + 1e-7):
            nst, exc = _cut(nst, State(st.y, 0.0, 0.0), "X2", exc)
        # A landing on M or 0 W to within floating point is rounding, not a cut: it is snapped to the bound, a
        # position change far below every tolerance (round 12).
        if m < nst.y <= m + ROUND_SNAP:
            nst = State(m, nst.v, nst.a)
        elif -ROUND_SNAP <= nst.y < 0:
            nst = State(0.0, nst.v, nst.a)
        if nst.y < 0:                                    # X4: nothing is below 0 W
            nst, exc = _cut(nst, State(0.0, 0.0, 0.0), "X4", exc)
        if nst.y > m:
            nst, exc = _cut(nst, State(m, 0.0, 0.0), "X3", exc)
        if exc and exc != "X5":
            # A cut replaces the state: the brake's trajectory no longer describes it, so planning resumes from it (fix
            # round 4: a brake left in force for a tick after X2 started the lead into a fall a tick late, 1.88 W above
            # it against P10's 0.24 W).
            self.key, self.braking = None, False
        self.fb = None if exc else fb_nst
        if math.isfinite(nst.y):
            self.y_ok = nst.y
        return nst, exc


# ---------------------------------------------------------------- running a plan

@dataclass
class Trace:
    r: list = field(default_factory=list)
    y: list = field(default_factory=list)
    v: list = field(default_factory=list)
    a: list = field(default_factory=list)
    on: list = field(default_factory=list)
    settle: list = field(default_factory=list)
    exc: list = field(default_factory=list)
    reset: list = field(default_factory=list)
    fell: list = field(default_factory=list)
    m: list = field(default_factory=list)
    unforeseen: list = field(default_factory=list)   # an unforeseeable event's effect is pending
    origin: list = field(default_factory=list)       # the engagement origin on a reset tick
    wasteful: int = 0
    held: list = field(default_factory=list)         # X5 on this tick: the input is not a number, the stop then a hold
    invalid: list = field(default_factory=list)      # the plan, cap or state was not a number: `erg_input_invalid` raised
    flat: list = field(default_factory=list)         # (value, last tick) of a flat piece in force, else None
    piece: list = field(default_factory=list)        # (start tick, slope, last tick, starts with a jump) of the piece in force
    events: list = field(default_factory=list)       # an event happened on this tick
    m_given: list = field(default_factory=list)      # the cap the easer was given (round 10: the input layer's contract)
    recalcs: int = 0          # trajectories computed (inputs that changed)
    y_init: float = 0.0      # the state before tick 0 (at rest unless v0 was given)
    v_init: float = 0.0


def run(blocks, events=(), t: Tuning = DEFAULT, origin: float | None = None, m0=2000.0,
        y0: float | None = None, v0: float = 0.0) -> Trace:
    blocks = [Block(b.ticks, b.frm, b.to) for b in blocks if b.ticks > 0]
    ev = {}
    for e in events:
        ev.setdefault(e.tick, []).append(e)
    ez = Easer(t)
    # The input layer (round 16, f625k), for each input (the cap, the ± offset, the engagement), in the order its
    # events arrive on a tick: the last valid value wins, and any invalid one raises the fault, which stays raised
    # while that input's latest value is invalid. A cap is valid if it is a number or +inf (none), below 0 W it is
    # 0 W; an offset or an engagement if it is a finite number. The easer gets the cap in force and the fault.
    cap_ok = lambda x: not (math.isnan(x) or x == -math.inf)
    mult = 1.0
    m_line = max(m0, 0.0) if cap_ok(m0) else math.inf   # the cap in force
    cap_bad, off_bad = not cap_ok(m0), False             # the latest cap / offset was invalid
    tr = Trace()
    st = None
    pending = origin is not None
    unforeseen = origin is not None      # an engagement is not known before it happens
    settle_left = 0
    prev_r, prev_s = None, 0.0
    line_key, line_full = None, []
    k = 0
    while k < sum(b.ticks for b in blocks):     # (a skip shortens a block)
        disc = reset = False
        tick_bad = False                 # an invalid value arrived on this tick
        if ev.get(k):
            unforeseen = True     # skip, ±/coach, cap or engagement: not known before it happens
        # A cap change applies first, so an engagement on the same tick starts at or below the new cap.
        for e in sorted(ev.get(k, []), key=lambda e: e.kind != "cap"):
            if e.kind == "offset":
                if math.isfinite(e.value):
                    mult, disc, off_bad = e.value, True, False
                else:
                    off_bad = tick_bad = True
            elif e.kind == "cap":
                if cap_ok(e.value):
                    m_line, cap_bad = max(e.value, 0.0), False
                else:
                    cap_bad = tick_bad = True
            elif e.kind == "skip":
                k0 = 0
                for idx, b in enumerate(blocks):
                    if k0 <= k < k0 + b.ticks:
                        done = k - k0
                        if done > 0 and idx + 1 < len(blocks):
                            blocks[idx] = Block(done, b.frm, b.frm + b.slope * done * DT)
                        break
                    k0 += b.ticks
            elif e.kind == "engage" and st is not None:
                if math.isfinite(e.value):
                    st, reset, pending = State(clamp(e.value, m_line)), True, True
                else:
                    tick_bad = True
                    if not reset:        # (no valid engagement earlier on this tick: the easer's fault, at rest)
                        st, reset, pending = State(e.value), True, True
        # The line under the cap in force, max(M, 0) of the last valid cap (round 14; round 15: a NaN or -inf
        # cap leaves the last valid one in force, as in the easer, so the checks never see M = NaN).
        me = m_line
        # The target before the clamp (the multiplier on every piece not yet ended): ±inf would clamp to M or 0 W,
        # NaN to anything; either is a fault, not a target (round 14).
        kk, finite = 0, math.isfinite(mult)
        for b in blocks:
            if kk + b.ticks > k:
                finite = finite and math.isfinite(b.frm) and math.isfinite(b.to)
            kk += b.ticks
        ez.plan_invalid = not finite or cap_bad or off_bad or tick_bad
        # The line is built from tick 0 and its pieces ending at or before k dropped last (segments), so the full line
        # is computed once per (blocks, multiplier, cap) and its tail taken: the same list, without rebuilding it on
        # every tick (a plan of 7 200 ticks rebuilt it 7 200 times).
        lkey = (tuple((b.ticks, b.frm, b.to) for b in blocks), mult, me)
        if lkey != line_key:
            line_key, line_full = lkey, segments(blocks, 0, mult, me)
        segs = [p for p in line_full if p.k0 + p.n > k]
        r = clamp(segs[0].at(k), me)
        if segs[0].k0 == k and k > 0 and not segs[0].joined:
            disc = True
        if st is None:
            if origin is not None:
                st, reset = State(clamp(origin, me) if math.isfinite(origin) else origin), True
            else:
                st = State(r if y0 is None else y0, v0, 0.0)
                tr.y_init, tr.v_init = st.y, st.v
        if any(e.kind == "cap" for e in ev.get(k, [])) and prev_r is not None and r > prev_r + prev_s * DT + 1e-6:
            disc = True    # a raised cap lets the line jump up
        origin_k = st.y if reset else None
        invalid_before = ez.invalid
        st, exc = ez.step(st, k, segs, me, reset or disc)
        invalid_now = ez.invalid > invalid_before
        on = abs(r - st.y) <= EPS
        unforeseen_now = unforeseen
        landed = on and abs(st.v - segs[0].s) <= 1e-6 and abs(st.a) <= 1e-5   # on the line, moving with it
        if landed and not ev.get(k):
            unforeseen = False
        if disc:
            pending = True
        if not on:
            settle_left = 0
        elif pending:
            pending, settle_left = False, SETTLE_AFTER_TICKS
        settle = (not on) or settle_left > 0 or pending
        if on and settle_left > 0:
            settle_left -= 1
        for lst, val in ((tr.r, r), (tr.y, st.y), (tr.v, st.v), (tr.a, st.a), (tr.on, on),
                         (tr.settle, settle), (tr.exc, exc), (tr.reset, reset),
                         (tr.fell, prev_r is not None and r < prev_r - 1e-12), (tr.m, me),
                         (tr.unforeseen, unforeseen_now), (tr.origin, origin_k),
                         (tr.held, ez.held), (tr.invalid, invalid_now),
                         (tr.flat, (r, segs[0].k0 + segs[0].n - 1) if segs[0].s == 0.0 else None),
                         (tr.piece, (segs[0].k0, segs[0].s, segs[0].k0 + segs[0].n - 1, segs[0].k0 == k and not segs[0].joined)),
                         (tr.events, bool(ev.get(k))), (tr.m_given, ez.m_given)):
            lst.append(val)
        prev_r = r
        prev_s = segs[0].s     # the backward slope of tick k+1 is the slope of the block in force at k
        k += 1
    tr.wasteful = ez.wasteful
    tr.recalcs = ez.recalcs
    return tr


def nan_window(k0: int, n: int | None, mult: float = 1.0) -> list[Event]:
    """Invalid input (round 19's generators, replacing the refusal windows of rounds 13-18): the ± offset is not a number
    from tick k0, for n ticks (then `mult` again, a valid offset), or to the end (n None)."""
    return [Event(k0, "offset", math.nan)] + ([] if n is None else [Event(k0 + n, "offset", mult)])


# ---------------------------------------------------------------- checks (§7.10.6)

class Report:
    def __init__(self):
        self.fails: list[str] = []
        self.worst = {"X2": 0.0, "X3": 0.0, "X4": 0.0}
        self.cuts = {"X2": 0, "X3": 0, "X4": 0, "X5": 0}
        self.where = {}
        self.recoveries = 0       # recoveries from X5 (an input not a number) whose landing was checked
        self.held_runs = 0        # X5 runs whose path was checked against the closed-form stop
        self.above_checked = 0    # downward steps whose time above the line was checked (P7, round 14)
        self.fall_lag = 0         # vertices into a fall whose lag above the line was checked (P10, fix round 2)
        self.plans = 0
        self.ff_plans = 0         # plans with every input valid, held to P8 (never held, the status never raised)
        self.invalid_ticks = 0    # ticks with an input not a number (`erg_input_invalid` raised), every plan

    def fail(self, msg):
        self.nfail = getattr(self, "nfail", 0) + 1
        kind = msg.split(": ", 1)[1].split(" ")[0:2] if ": " in msg else ["?"]
        self.kinds = getattr(self, "kinds", {})
        self.kinds[" ".join(kind)] = self.kinds.get(" ".join(kind), 0) + 1
        if len(self.fails) < 25:
            self.fails.append(msg)


def bounds(t: Tuning) -> dict:
    """The slope change each cut may make on the sent positions (ADR-0002 §7.10.2's table)."""
    step = t.a_max * DT
    # X3 (round 15): a step down to M at rest, or with the falling slope it can still stop on the line, so the
    # slope may change by a fall's full rate (a cap under a command falling at r↓).
    return {"X2": t.r_up + step, "X3": max(t.r_up, t.r_dn) + step, "X4": t.r_dn + step}


CUTS = ("X2", "X3", "X4")


def cap_window(tr: Trace, k: int) -> bool:
    """True if a finite-difference window ending at tick k contains a cap drop's position step."""
    for d in (1, 2):
        j = k - d
        if j >= 1 and tr.m[j] < tr.m[j - 1] - 1e-12 and tr.y[j - 1] > tr.m[j] + 1e-9:
            return True
    return False


def landing_bound(t: Tuning, delta: float, v0: float, a0: float = 0.0) -> float:
    """P4/P7's bound from any state: the time to be on (rise) or at/below (fall) a held line `delta`
    away (signed), starting with slope v0 and curvature a0. From rest it is Δ/r + T_e + 0.75 s,
    T_e = τ rising and τ(1 + f)/2 falling (§7.10.2). A moving state adds easing it out: unwinding
    the curvature (|a0|/j, which adds a0²/(2j) to the slope), then stopping the slope (v/a_max +
    a_max/j), and the distance covered meanwhile."""
    up = delta > 0
    r = t.r_up if up else t.r_dn
    t_e = t.ease if up else t.ease * (1 + t.factor) / 2
    if not v0 and not a0:
        return abs(delta) / r + t_e + 0.75
    v_eff = abs(v0) + a0 * a0 / (2 * t.j_max)
    stop_t = abs(a0) / t.j_max + v_eff / t.a_max + t.a_max / t.j_max
    stop_d = v_eff * stop_t
    return (abs(delta) + stop_d) / r + t_e + stop_t + 0.75


def check_landing(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """P4 and P7 on every plan: wherever a flat piece starts (a step, a ramp's end, an event, an
    engagement), the command reaches it within landing_bound, if the piece and the plan last that
    long without a further event. A command stuck off a held line fails here."""
    for k in range(1, len(tr.y)):
        f = tr.flat[k]
        if f is None or (tr.flat[k - 1] is not None and tr.flat[k - 1][0] == f[0] and not tr.events[k]
                         and not tr.reset[k]):
            continue
        val, last = f
        y0 = tr.origin[k] if tr.reset[k] else tr.y[k - 1]
        v0 = 0.0 if tr.reset[k] else tr.v[k - 1]
        a0 = 0.0 if tr.reset[k] else tr.a[k - 1]
        delta = val - y0
        if not all(map(math.isfinite, (delta, v0, a0))):   # an engagement not a number: X5's (check_held, D5)
            continue
        if abs(delta) <= EPS and abs(v0) < 1e-9:
            continue
        bound = landing_bound(t, delta, v0, a0)
        n = int(math.ceil(bound / DT))
        # Held within the window (X5, an input not a number): P4/P7 are not promised while held; the landing
        # after it is check_recovery's (its bound measured from the recovery tick).
        if any(tr.held[k:k + n + 1]):
            continue
        if k + n > min(last, len(tr.y) - 1) or any(tr.events[k + 1:k + n + 1]) or any(tr.reset[k + 1:k + n + 1]):
            continue
        ok = (lambda y: y <= val + EPS) if delta < 0 else (lambda y: abs(y - val) <= EPS)
        if not any(ok(tr.y[j]) for j in range(k, k + n + 1)):
            rep.fail(f"{name} k={k}: P4/P7 not at the held line {val:.2f} W within {bound:.2f} s"
                     f" (from {y0:.2f} W, slope {v0:.2f} W/s)")


def ramp_bound(t: Tuning, delta: float, v0: float, a0: float, s: float) -> float:
    """P7 (round 14) and D5 onto a line of slope s strictly within the rates: landing_bound in the line's
    frame, with the real closing rates r↑ − s (catching up from below) and r↓ + s (coming down from
    above), the slope taken relative to the line, and the ease to the rider's full falling rate. Both
    stay finite and positive for every s strictly within the rates, so the bound stays finite and tight as s → 0±
    (round 14: rounds 11–13 closed a gap above a rising line at s, the command holding while the line
    came up to it; f625i: at 0.17 W/s the line never reached it).
    - The catch-up's direction is the sign of the gap left once the relative slope is stopped (round
      13b: from rest at a 16.5 W/s ramp's start, r↑ = 20 W/s, the gap opens behind the line while the
      command speeds up); where that sign is not known from the bounds, the slower rate.
    - Where the line comes to a command that waits for it (a falling line above it: safe braking) or
      the command reaches it at rest (a rising line below it: step 5 meets the line at rest), the
      command then changes its slope from rest to s, and the line passes it meanwhile by at most
      |s|·T_s/2 (T_s = |s|/a_max + a_max/j_max bounds the jerk-limited slope change's duration, which
      covers half the line's travel): that overshoot is closed at the opposite relative rate (round
      13b, xs990000#1063: 18.69 W/s down at r↓ = 20 W/s, closed at 1.31 W/s)."""
    up, dn = t.r_up - s, t.r_dn + s
    rate_up, rate_dn = up, dn
    v_rel = v0 - s
    v_eff = abs(v_rel) + a0 * a0 / (2 * t.j_max)
    stop_t = abs(a0) / t.j_max + v_eff / t.a_max + t.a_max / t.j_max if (v_rel or a0) else 0.0
    # At most this far, in the direction of the relative slope: unwinding the curvature (|a0|/j at up to
    # v_eff), then the jerk-limited stop from v_eff, which covers v_eff·T/2 with T ≤ v_eff/a_max + a_max/j.
    stop_d = v_eff * (abs(a0) / t.j_max + (v_eff / t.a_max + t.a_max / t.j_max) / 2) if (v_rel or a0) else 0.0
    # The gap left after the stop lies between delta and delta − sign(v_rel)·stop_d (curvature: either).
    lo_g, hi_g = (delta - stop_d, delta + stop_d) if a0 else (
        (delta - stop_d, delta) if v_rel > 0 else (delta, delta + stop_d) if v_rel < 0 else (delta, delta))
    if lo_g > 0:
        r = rate_up
    elif hi_g < 0:
        r = rate_dn
    else:
        r = min(rate_up, rate_dn)
    t_s = abs(s) / t.a_max + t.a_max / t.j_max
    over = 0.0
    if hi_g > 0 and s < 0:
        over = max(over, abs(s) * t_s / 2 / dn + t_s)
    if lo_g < 0 and s > 0:
        over = max(over, s * t_s / 2 / up + t_s)
    d = abs(delta) + stop_d
    return d / r + over + t.ease * (1 + t.factor) / 2 + stop_t + 0.75


def check_recovery(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """D5, the landing after X5 (round 13; round 19: X5 is the input layer's hold): on the tick the input is valid
    again and normal planning resumes, the command is on a held line (from below), or at or below it (from
    above), within landing_bound from the state it recovers from; on a ramp strictly within the
    rates, within ramp_bound. Measured from the recovery tick, if the piece and the plan last that
    long with no further event, engagement or held tick. (The tick the input is valid again carries its event: the
    valid offset or cap; that is the recovery tick.)"""
    n = len(tr.y)
    for k in range(1, n):
        if not tr.held[k - 1] or tr.held[k] or tr.reset[k] or (tr.events[k] and not tr.invalid[k - 1]):
            continue
        k0, s, last, jumped = tr.piece[k]
        y0, v0, a0 = tr.y[k - 1], tr.v[k - 1], tr.a[k - 1]
        if s == 0.0:
            delta = tr.r[k] - y0
            if abs(delta) <= EPS and abs(v0) < 1e-9:
                continue
            bound = landing_bound(t, delta, v0, a0)
        elif -t.r_dn < s < t.r_up:
            delta = (tr.r[k] - s * DT) - y0
            if abs(delta) <= EPS and abs(v0 - s) < 1e-9:
                continue
            bound = ramp_bound(t, delta, v0, a0, s)
        else:
            continue
        end = k + int(math.ceil(bound / DT))
        if (end > min(last, n - 1) or any(tr.events[k + 1:end + 1]) or any(tr.reset[k + 1:end + 1])
                or any(tr.held[k:end + 1])):
            continue
        rep.recoveries += 1
        ok = (lambda j: tr.y[j] <= tr.r[j] + EPS) if delta < 0 else (lambda j: abs(tr.y[j] - tr.r[j]) <= EPS)
        if not any(ok(j) for j in range(k, end + 1)):
            rep.fail(f"{name} k={k}: X5 recovery not on the line (slope {s:.2f} W/s) within {bound:.2f} s"
                     f" (from {y0:.2f} W, {delta:+.2f} W off, slope {v0:.2f} W/s)")


def check_above(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """P7 on every line (round 14, f625i): after a downward step (a skip, ±/coach, cap or a jump down of
    the line), a command above the line is at or below it within the bound: landing_bound onto a held
    line (P7 as before), ramp_bound onto a line of slope s strictly within the rates, rising or falling.
    The rider or coach lowering the load takes effect in bounded time whatever the line's slope.
    Measured from the step's tick, if the piece and the plan last that long with no further event,
    engagement or held tick."""
    n = len(tr.y)
    for k in range(1, n):
        k0, s, last, jumped = tr.piece[k]
        if tr.reset[k] or not (tr.events[k] or jumped) or not -t.r_dn < s < t.r_up:
            continue
        y0, v0, a0 = tr.y[k - 1], tr.v[k - 1], tr.a[k - 1]
        delta = (tr.r[k] - s * DT) - y0
        if not math.isfinite(delta) or delta >= -EPS:
            continue
        bound = landing_bound(t, delta, v0, a0) if s == 0.0 else ramp_bound(t, delta, v0, a0, s)
        end = k + int(math.ceil(bound / DT))
        if (end > min(last, n - 1) or any(tr.events[k + 1:end + 1]) or any(tr.reset[k + 1:end + 1])
                or any(tr.held[k:end + 1])):
            continue
        rep.above_checked += 1
        if not any(tr.y[j] <= tr.r[j] + EPS for j in range(k, end + 1)):
            rep.fail(f"{name} k={k}: P7 still above the line (slope {s:.2f} W/s) after {bound:.2f} s"
                     f" (from {y0:.2f} W, {delta:+.2f} W off, slope {v0:.2f} W/s)")


def check_below(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """P9, no fall under the plan's lower envelope (round 19, fix round 1; the f712d falsifier): a step that falls never
    ends more than ε below the lowest value the line takes within H ticks of it, back or ahead, H the longest stop
    (a_max/j_max to unwind, then from the full falling rate: r↓/a_max + a_max/j_max) plus a tick. Ahead: the easer may
    lead below the line in force, never below every level the line reaches within the time it needs to come to rest.
    Back: where the line jumps up past a falling command (300 W, 0 W for 1 s, then 200 W), the command eases out of
    the fall it was in (P1), within one stop.
    Not judged while an unforeseeable event is pending (a jump up of the line under a falling command: the command
    then eases out of its fall, under the plan, as P1 allows), on an engagement tick, during X5 (D4: the stop), or where
    an event, an engagement or the plan's end falls inside the window (the line ahead was not known)."""
    n = len(tr.y)
    h = stop_horizon(t)
    for k in range(1, n):
        if (tr.unforeseen[k] or tr.reset[k] or tr.held[k] or k + h >= n or any(tr.events[k + 1:k + h + 1])
                or any(tr.reset[k + 1:k + h + 1]) or not tr.y[k] < tr.y[k - 1] - 1e-9):
            continue
        env = min(tr.r[max(0, k - h):k + h + 1])
        if tr.y[k] < env - EPS - TOL:
            rep.fail(f"{name} k={k}: P9 fell to {tr.y[k]:.3f} W, {env - tr.y[k]:.3f} W under the line's lower envelope"
                     f" {env:.3f} W within {h} ticks")
            return


# P10's reference (fix round 4, the f712g falsifier, blocker 3): its own closed forms, written apart from the easer's
# (slope_change, profile_at, landing, root), from the limits as ADR-0002 §7.10.2 states them (not Tuning's properties),
# so a change to the easer's primitives cannot move the reference with it.

def ref_limits(t: Tuning) -> tuple[float, float]:
    """(a, j): the curvature and jerk limits, a = 2·rise/τ, j = 4·rise/τ² (§7.10.2)."""
    return 2 * t.rise / t.ease, 4 * t.rise / t.ease ** 2


def ref_change(v: float, a: float, target: float, t: Tuning) -> list[tuple[float, float]]:
    """The time-optimal change of slope from (v, a) to (target, 0) under the limits: (duration, jerk) segments. The
    curvature first moves towards the side the target lies on from the slope reached by unwinding it now, peaks (at
    most at the limit, then holds) and unwinds."""
    a_lim, j_lim = ref_limits(t)
    unwound = v + a * abs(a) / (2 * j_lim)
    if abs(target - unwound) <= 1e-12 and abs(a) <= 1e-12:
        return []
    sg = 1.0 if target > unwound else -1.0
    dv, a0 = sg * (target - v), sg * a              # the change and the curvature, mirrored to a rise
    peak, hold = math.sqrt(max(j_lim * dv + a0 * a0 / 2, 0.0)), 0.0
    if peak > a_lim:
        peak, hold = a_lim, max(0.0, (dv - (2 * a_lim * a_lim - a0 * a0) / (2 * j_lim)) / a_lim)
    return [(max(0.0, (peak - a0) / j_lim), sg * j_lim), (hold, 0.0), (peak / j_lim, -sg * j_lim)]


def ref_at(x: float, v: float, a: float, segs: list[tuple[float, float]], tt: float) -> tuple[float, float, float]:
    """(position, slope, curvature) tt seconds into a profile, then at constant slope."""
    for dur, jerk in segs:
        if jerk == 0.0 and abs(a) < 1e-9:
            a = 0.0                                  # a hold after a change: its curvature's float residue is none
        h = min(dur, tt)
        x, v, a = x + h * (v + h * (a / 2 + jerk * h / 6)), v + h * (a + jerk * h / 2), a + jerk * h
        tt -= h
        if tt <= 0:
            return x, v, a
    return x + v * tt, v, 0.0


def ref_duration(segs) -> float:
    return sum(d for d, _ in segs)


def ref_landing(u: float, a: float, d: float, up: float, dn: float, t: Tuning) -> list[tuple[float, float]]:
    """The landing of §7.10.2 (a change of slope to a peak p, a cruise at p, the stop), from slope u and curvature a,
    a displacement d, at rest at its end, slopes within [-dn, up]: the peak by bisection on the displacement."""
    _, j_lim = ref_limits(t)
    stop = ref_change(u, a, 0.0, t)
    x_stop = ref_at(0.0, u, a, stop, ref_duration(stop))[0]
    if abs(d - x_stop) <= 1e-12 * max(1.0, abs(d)):
        return stop
    sg = 1.0 if d > x_stop else -1.0
    rate = up if sg > 0 else dn
    if not rate > 0:
        return stop

    def shape(p, cruise=0.0):
        return ref_change(u, a, sg * p, t) + [(cruise, 0.0)] + ref_change(sg * p, 0.0, 0.0, t)

    def short(p):                                   # > 0: the profile at peak p goes past d
        s = shape(p)
        return sg * (ref_at(0.0, u, a, s, ref_duration(s))[0] - d)

    at_rate = short(rate)
    if at_rate <= 0:
        return shape(rate, -at_rate / rate)
    lo, hi = 0.0, rate
    p_unwound = sg * (u + a * abs(a) / (2 * j_lim))
    if 0.0 < p_unwound < rate:
        if short(p_unwound) < 0:
            lo = p_unwound
        else:
            hi = p_unwound
    for _ in range(200):
        mid = (lo + hi) / 2
        if mid <= lo or mid >= hi:
            break
        if short(mid) < 0:
            lo = mid
        else:
            hi = mid
    return shape(hi)


class RefPath:
    """A reference path: a profile from (x0, v0, a0) at tick j0 in a frame n0 + s·k·Δt (absolute where s = n0 = 0),
    sampled at ticks in absolute terms, then `then` (another RefPath) after its own start tick, if set."""

    def __init__(self, j0: int, x0: float, v0: float, a0: float, segs, n0: float = 0.0, s: float = 0.0):
        self.j0, self.x0, self.v0, self.a0, self.segs, self.n0, self.s = j0, x0, v0, a0, segs, n0, s
        self.end = j0 + ref_duration(segs) / DT
        self.then = None

    def at(self, k: int) -> tuple[float, float, float]:
        if self.then is not None and k > self.then.j0:
            return self.then.at(k)
        p, w, c = ref_at(self.x0, self.v0, self.a0, self.segs, (k - self.j0) * DT)
        return self.n0 + self.s * k * DT + p, w + self.s, c

    def landed(self) -> float:
        return self.then.landed() if self.then is not None else self.end


def ref_land_on(j: int, y: float, v: float, a: float, n0: float, s2: float, vmax: float, vmin: float,
                t: Tuning) -> RefPath | None:
    """The landing onto the line n0 + s2·k·Δt from (y, v, a) at tick j, in the line's frame, slopes within [vmin, vmax],
    or None where the frame allows no motion."""
    up, dn = vmax - s2, s2 - vmin
    if up <= 0 or dn <= 0:
        return None
    rel, u = y - (n0 + s2 * j * DT), v - s2
    return RefPath(j, rel, u, a, ref_landing(u, a, -rel, up, dn, t), n0, s2)


def p10_entries(tr: Trace, t: Tuning, k0: int):
    """P10's references for the falling piece that starts at tick k0 (see check_fall_lag), as (tier, kind, start tick,
    path, lead): tier "a" from the plan's own state (independent of the command), tier "b" from the command's."""
    p0, s2, last, jumped = tr.piece[k0]
    q0, s1, _, _ = tr.piece[k0 - 1]
    j1 = tr.piece[q0][3]            # the piece before starts with a jump (the flag is set on its first tick only)
    n0 = tr.r[k0] - s2 * k0 * DT
    rates = (t.r_up, -t.r_dn)
    tracked = lambda s: -t.r_dn < s < t.r_up
    settled = lambda j, s: (0 <= j and abs(tr.y[j] - tr.r[j]) <= EPS and abs(tr.v[j] - s) <= 1e-6
                            and abs(tr.a[j]) <= 1e-5)
    out = []
    caps = (min(t.r_up, s1), -t.r_dn) if s2 < s1 else (t.r_up, max(-t.r_dn, s1))

    def anchored(j_from, j_to, s):
        """No lag above a falling target (owner ruling 2026-12-14, round 10): the command was settled on the line
        (slope s) at some tick of [j_from, j_to], with no event, engagement or invalid input since. From then on the plan
        alone says where it should be: on that line, up to the reference's start. Fix round 4 required it settled exactly
        at the reference's start, so a command that left the line early (a lead mistimed, a brake left on) escaped tier
        a."""
        for j in range(j_to, max(j_from, 0) - 1, -1):
            if any(tr.events[j + 1:j_to + 1]) or any(tr.reset[j + 1:j_to + 1]) or any(tr.held[j:j_to + 1]):
                return False
            if settled(j, s):
                return True
        return False

    def lead_start(v_of, a_of):
        """Step 3's lead into the vertex: the first tick k on the piece before it from which half the change of slope
        to s2 from the state at k − 1, plus a tick, reaches the vertex (None if none: the lead is due at its start)."""
        for k in range(q0 + 1, k0):
            if (k0 - (k - 1)) * DT <= ref_duration(ref_change(v_of(k - 1), a_of(k - 1), s2, t)) / 2 + DT + 1e-9:
                return k
        return None

    # Tier a: the plan's own state, where the command was required to be settled on the line.
    if jumped:
        sp = tr.piece[k0 - 1][1]
        if anchored(tr.piece[k0 - 1][0], k0 - 1, sp):
            out.append(("a", "a jump", k0 - 1, ref_land_on(k0 - 1, tr.r[k0 - 1], sp, 0.0, n0, s2, *rates, t), False))
    elif tracked(s1) and s1 != s2:
        ks = lead_start(lambda k: s1, lambda k: 0.0)
        if ks is not None and anchored(q0, ks - 1, s1):
            # Under the rates (fix round 4, round 9: the lead's caps were never tighter, and the design passes the
            # reference without them: on 400 references 1 differed, 0.01 W tighter).
            out.append(("a", "a lead", ks - 1, ref_land_on(ks - 1, tr.r[ks - 1], s1, 0.0, n0, s2, *rates, t), True))
    elif q0 >= 1 and not j1 and tr.piece[q0 - 1][0] < q0 and tracked(tr.piece[q0 - 1][1]):
        # A piece at or beyond a rate before the fall, chased (step 4) from the tick it starts, the command settled on
        # the piece before it there: the landing onto the fall's line from the line's state at the chase's start, under
        # the rates, never faster upwards than that state (round 9: a rise at or beyond r↑ reversing into the fall, or a
        # fall beyond r↓ easing into it. Fix round 4 followed the chase first and turned or led later; the bound is the
        # same: a reversal's height is 0 either way, where the height bound alone holds the command within ε of the line
        # over the whole window, and from a chase at r↓ the landing onto a line far below cruises at r↓ as the chase
        # does. On 400 references of the grids and fix round 4's plans the heights were identical).
        s0 = tr.piece[q0 - 1][1]
        if anchored(tr.piece[q0 - 1][0], q0, s0):
            # From the piece before's line carried one tick on (round 10): at a joined vertex that is the line at q0,
            # but where the cap clamps the line (the raw line falling through M during the chased piece) the line at q0
            # steps down from M by more than s0·Δt, a state no command settled before it could be in (rand 7#1814).
            land = ref_land_on(q0, tr.r[q0 - 1] + s0 * DT, s0, 0.0, n0, s2, min(max(s0, 0.0), t.r_up), -t.r_dn, t)
            if land is not None:
                out.append(("a", "a reversal from a chase" if s1 > 0 else "a lead from a chase", q0, land, False))
    # Tier b: from the command's own state, the state the design plans the piece from (as fix round 3's P10).
    lead_ok, ks = False, k0
    if not jumped and s2 != s1 and (s2 < s1 or s1 < 0):
        k_l = lead_start(lambda k: tr.v[k], lambda k: tr.a[k])
        if k_l is not None:
            ks = k_l
            off = tr.y[ks - 1] - tr.r[ks - 1]
            lead_ok = (abs(off) <= EPS or (off > 0 and s1 <= 0)) if s2 < s1 else True
    if lead_ok:
        out.append(("b", "a lead", ks - 1,
                    ref_land_on(ks - 1, tr.y[ks - 1], tr.v[ks - 1], tr.a[ks - 1], n0, s2, *caps, t), True))
    else:
        j = k0 - 1 if jumped else k0
        out.append(("b", "a jump" if jumped else "an entry off the line", j,
                    ref_land_on(j, tr.y[j], tr.v[j], tr.a[j], n0, s2, *rates, t), False))
    return [e for e in out if e[3] is not None]


def check_fall_lag(tr: Trace, t: Tuning, rep: Report, name: str, scale_h: float = 1.0, scale_t: float = 1.0,
                   tiers: str = "ab", record: list | None = None) -> None:
    """P10, no lag above a falling line (round 19, fix rounds 2-4; the f712e, f712f and f712g falsifiers; P7's
    counterpart for a line that falls): every piece that falls strictly within the rates (−r↓ < s2 < 0), entered at a
    joined vertex or by a jump, is judged against references derived from the design: round 19's closed-form landing
    onto that piece's line (extended back), in its frame, computed by P10's own closed forms (ref_*), from:
    - tier a, the plan's own state (fix round 4: independent of the command), where the command was required to be
      settled on the line (within ε, moving with it, no curvature): settled on it at any tick since the piece before
      the reference's began, with no event, engagement or invalid input since (round 10, the owner's ruling: no lag
      above a falling target; `anchored` in p10_entries):
      - a lead (step 3) into the vertex from the piece before it, within the rates: from the line's state at the tick
        before the lead starts (the first tick from which half the change of slope from the line's own, plus a tick,
        reaches the vertex), under the lead's caps ([−r↓, min(r↑, s1)], or [max(−r↓, s1), r↑] where the fall eases);
      - a piece at or beyond a rate before it, chased from the line's state at its start (the piece before it within
        the rates): a fall beyond r↓ easing into this one, the lead from the chase under the rates; a rise at or beyond
        r↑ reversing into it, the landing onto the falling line never faster upwards than the chase, taken at the latest
        tick from which it stays at or below the plan line;
      - a jump: from the line's state before it, under the rates;
    - tier b, the command's own state (fix round 3), on every such piece: the state its lead starts from (step 3's
      timing from the command's state, the command on the line or above a line that does not rise, or a fall that
      eases), else the state before a jump or at a joined vertex (the line's backward-slope convention).
    Bounds, for each reference: the command is never higher above the line than the reference's highest point at or
    after the vertex (at least 0) plus ε, and at or below the line (within ε) from the tick after the reference has
    landed. Judged from the vertex until the first of: the fall's end could start easing out (half a stop to rest from
    s2 plus a tick before the piece ends); the tick before the reference's own stop would end under the level the piece
    ends at (safe braking below never falls under it), under 0 W (round 10: X4) or under P9's envelope where it bottoms
    out (round 10: no command may fall under it); the tick before the reference would start the lead into the
    next vertex where the fall eases or ends. Not judged where an event, an engagement, X5 or an unforeseeable effect
    falls in that window, or the trace ends first. scale_h and scale_t (1 in the suite) scale the height above ε and
    the time bound (P10's self-test: half of either fails, fall_lag); `tiers` picks the tiers, `record` collects
    (tier, k0, height, k_end, kind) for the self-test."""
    n = len(tr.y)
    a_lim, j_lim = ref_limits(t)
    h9 = stop_horizon(t)
    for k0 in range(2, n):
        p0, s2, last, jumped = tr.piece[k0]
        if p0 != k0 or not (-t.r_dn < s2 < 0) or last + 1 >= n:
            continue
        s1 = tr.piece[k0 - 1][1]
        kz0 = last - (int(math.ceil((abs(s2) / a_lim + a_lim / j_lim) / 2 / DT)) + 1)
        if kz0 < k0:
            continue
        for tier, kind, ks, path, _ in p10_entries(tr, t, k0):
            if tier not in tiers:
                continue
            w = slice(min(ks + 1, k0), kz0 + 1)
            if any(tr.events[w]) or any(tr.reset[w]) or any(tr.held[w]) or any(tr.unforeseen[w]):
                continue
            kz = kz0
            for k in range(k0, kz + 1):
                y_ref, v_ref, a_ref = path.at(k)
                stop = ref_change(v_ref, a_ref, 0.0, t)
                lowest, tl = min((ref_at(y_ref, v_ref, a_ref, stop, tt)[0], tt)
                                 for tt in [i * ref_duration(stop) / 16 for i in range(17)])
                # Round 10: nor under 0 W (X4) nor under P9's envelope where that stop bottoms out (all 166#1501: a jump
                # reference that keeps the steep fall to the jump bottoms 12 W under it; no command may, P9).
                kl = min(k + int(round(tl / DT)), n - 1)
                env = min(tr.r[max(0, kl - h9):kl + h9 + 1])
                if lowest < max(max(tr.r[last], env) - EPS / 2, 0.0):
                    kz = k - 1
                    break
            nx0, nxs, _, nxj = tr.piece[last + 1]
            if nx0 == last + 1 and not nxj and s2 < nxs <= 0:
                for k in range(k0 + 1, kz + 1):
                    _, v_ref, a_ref = path.at(k - 1)
                    if (last + 1 - (k - 1)) * DT <= ref_duration(ref_change(v_ref, a_ref, nxs, t)) / 2 + DT + 1e-9:
                        kz = k - 1
                        break
            if kz < k0:
                continue
            rep.fall_lag += 1
            end = path.landed()
            line = lambda k: tr.r[k0] + s2 * (k - k0) * DT
            height = scale_h * max(0.0, max(path.at(k)[0] - line(k) for k in range(k0, kz + 1)))
            k_end = k0 + int(math.ceil(scale_t * (math.ceil(end) + 1 - k0)))
            if record is not None:
                record.append((tier, k0, height, k_end, kind))
            over = max(tr.y[k] - tr.r[k] for k in range(k0, kz + 1))
            if over > height + EPS + TOL:
                rep.fail(f"{name} k={k0}: P10{tier} {over:.2f} W above the falling line ({s1:.2f} -> {s2:.2f} W/s, "
                         f"{kind}), the reference {height:.2f} W")
                return
            bad = [k for k in range(max(k0, k_end), kz + 1) if tr.y[k] - tr.r[k] > EPS + TOL]
            if bad:
                rep.fail(f"{name} k={k0}: P10{tier} still {tr.y[bad[0]] - tr.r[bad[0]]:.2f} W above the falling line "
                         f"{(bad[0] - k0) * DT:.2f} s on ({s1:.2f} -> {s2:.2f} W/s, {kind}), the reference landed by "
                         f"{(k_end - k0) * DT:.2f} s")
                return


def check_cap_floor(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """X3 never undershoots (round 16, f625k K12): after a cap cut at tick k, the command does not fall below the
    line it capped there, min(line_k, M), by more than ε, until it has landed on the line (within ε and moving
    with it: its slope the line's, no curvature), the line moves on to its next piece, an event, an engagement or
    X5; that is the floor the cut keeps its slope for (_at_cap). Round 17 (f625l): it stopped at the
    first tick within ε of the line, so a command falling through the line there went on to 179 W under a 300 W
    line unchecked; passing through is not landing. Near the trace's end the line ahead is unseen, so it stops.
    Falling below it is the failure. A line that rises past the command afterwards does not raise the floor, and a
    lead into the line ahead (step 3: within one slope change, max(r↑, r↓)/a_max + a_max/j_max) lowers it.
    The cut keeps only the falling slope (and curvature) whose stop stays on that line; keeping a negative
    curvature after reducing the slope fell 237.5 W below a flat 300 W line at (50, ×4, 4)."""
    n = len(tr.y)
    ahead = int(math.ceil((max(t.r_up, t.r_dn) / t.a_max + t.a_max / t.j_max) / DT))
    for k in range(n):
        if tr.exc[k] != "X3":
            continue
        for j in range(k, n):
            if j > k and (tr.events[j] or tr.reset[j] or tr.held[j] or tr.exc[j] in CUTS
                          or tr.piece[j][0] != tr.piece[k][0]):
                break
            if j + ahead >= n:      # the line ahead runs past the trace (the plan's end): the lead into it is unseen
                break
            if j > k and abs(tr.y[j - 1] - tr.r[j - 1]) <= EPS and abs(tr.v[j - 1] - tr.piece[j - 1][1]) <= 1e-6 \
                    and abs(tr.a[j - 1]) <= 1e-5:
                break               # landed on the line, moving with it (not merely passing through)
            floor = min(tr.r[k], tr.m[k], min(tr.r[j:j + ahead + 1]))
            if tr.y[j] < floor - EPS and (j == k or tr.y[j] < tr.y[j - 1] - 1e-9):
                rep.fail(f"{name} k={j}: below the capped line after X3 at k={k}: {tr.y[j]:.3f} W < {floor:.3f} W - ε")
                return


def check_state(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """The state the easer plans from is the state it sent (round 14): over a tick at piecewise-constant
    jerk, the position step is Δt·(v0 + v1)/2 − (a1 − a0)·Δt²/12 to within j_max·Δt³/6. Ticks with a cut
    (a position step by definition) or an engagement are not tested. A trajectory sampled past its end
    that moves the position but reports another slope fails here (mutant: the meet's end riding the
    line while reporting rest)."""
    tol = t.j_max * DT ** 3 / 6 + 1e-6
    for k in range(1, len(tr.y)):
        if tr.reset[k] or tr.exc[k] in CUTS:
            continue
        want = DT * (tr.v[k - 1] + tr.v[k]) / 2 - (tr.a[k] - tr.a[k - 1]) * DT * DT / 12
        if abs(tr.y[k] - tr.y[k - 1] - want) > tol:
            rep.fail(f"{name} k={k}: state not the one sent: Δy {tr.y[k] - tr.y[k - 1]:.6f} W, from the slope and"
                     f" curvature {want:.6f} W (tolerance {tol:.2g} W)")
            return


def check_held(tr: Trace, t: Tuning, rep: Report, name: str) -> None:
    """X5's path (the input is not a number): from its first tick, the command follows the closed-form
    time-optimal stop from the state it had (jerk-limited, within a_max and j_max), then holds at
    rest. Checked tick by tick to 1e-6 W until the input is valid again, an unforeseeable event or an
    engagement changes the state, or a cut does (each judged by its own bound and domain)."""
    n = len(tr.y)
    k = 0
    while k < n:
        if not tr.held[k] or tr.exc[k] in CUTS:
            k += 1
            continue
        if tr.reset[k]:
            y0, v0, a0 = tr.origin[k], 0.0, 0.0
        elif k == 0:
            y0, v0, a0 = tr.y_init, tr.v_init, 0.0
        else:
            y0, v0, a0 = tr.y[k - 1], tr.v[k - 1], tr.a[k - 1]
        if not all(map(math.isfinite, (y0, v0, a0))):   # a state not a number: replaced at rest (step 1)
            k += 1
            continue
        prof = slope_change(v0, a0, 0.0, t)
        rep.held_runs += 1
        j = k
        while (j < n and tr.held[j] and tr.exc[j] not in CUTS
               and (j == k or (not tr.events[j] and not tr.reset[j]))):
            want = profile_at(y0, v0, a0, prof, (j - k + 1) * DT)[0]
            if abs(tr.y[j] - want) > 1e-6:
                rep.fail(f"{name} k={j}: X5 off the closed-form stop from tick {k} "
                         f"(y={tr.y[j]:.6f}, the stop {want:.6f})")
                break
            j += 1
        k = max(j, k + 1)


def check_status(tr: Trace, rep: Report, name: str) -> None:
    """P8 (round 19): the easer never refuses and is never held while every input is valid. X5 runs exactly on the ticks
    whose input is not a number, and `erg_input_invalid` (the status, the trace's `invalid`) is raised on exactly those."""
    bad = [k for k in range(len(tr.y)) if tr.held[k] != tr.invalid[k]]
    if bad:
        rep.fail(f"{name} k={bad[0]}: P8 held {tr.held[bad[0]]} with the input invalid {tr.invalid[bad[0]]}")
    if not any(tr.invalid):
        rep.ff_plans += 1
    rep.invalid_ticks += sum(tr.invalid)


def check(tr: Trace, t: Tuning, rep: Report, name: str, y_start: float) -> None:
    """Every property on the SENT positions y_k: slope, curvature and jerk are their finite
    differences, so a cut cannot hide behind the easer's internal state. A window of finite
    differences that contains a cut is judged by that cut's bound and domain instead."""
    rep.plans += 1
    # The input layer's contract (rounds 15 and 16, round 10 as a property): the cap in force is a number >= 0 (or +inf)
    # on every tick, and it is the cap the easer is given.
    for k in range(len(tr.y)):
        m, mg = tr.m[k], tr.m_given[k]
        if not m >= 0.0 or not (mg == m or (math.isinf(mg) and math.isinf(m))):
            rep.fail(f"{name} k={k}: the cap in force {m!r} W (given to the easer: {mg!r} W) is not the input layer's: a "
                     f"number >= 0, the last valid cap")
            return
    if tr.wasteful:
        rep.fail(f"{name}: {tr.wasteful} trajectories computed on an unchanged input (step 7)")
    bnd = bounds(t)
    # The limits as ADR-0002 §7.10.2 states them, computed here and not taken from the easer, so a
    # change to the easer's mapping cannot move the check with it.
    a_lim, j_lim = 2 * t.rise / t.ease, 4 * t.rise / t.ease ** 2
    tol_v, tol_a, tol_j = 1e-6, 1e-5, 1e-4
    ys, cut, start = [], [], 0
    for k in range(len(tr.y)):
        y, r, exc, m = tr.y[k], tr.r[k], tr.exc[k], tr.m[k]
        if any(math.isnan(x) or math.isinf(x) for x in (y, tr.v[k], tr.a[k])):
            rep.fail(f"{name} k={k}: NaN")
            return
        if tr.held[k]:
            rep.cuts["X5"] += 1
        if tr.reset[k]:            # an engagement restarts from rest at its origin
            # (an origin not a number is replaced at rest, step 1 of X5: the value sent on that tick)
            o = tr.origin[k] if math.isfinite(tr.origin[k]) else y
            ys, cut, start = [o, o, o], [False, False, False], k
        elif k == 0:
            y0 = tr.y_init
            if tr.v_init == 0.0:
                ys, cut = [y0, y0, y0], [False, False, False]
            else:
                ys, cut = [y0], [False]
        prev = ys[-1]
        ys.append(y)
        is_cut = exc in CUTS
        cut.append(is_cut)
        n = len(ys) - 1
        vs = (ys[n] - ys[n - 1]) / DT
        cap_drop = (exc == "X3" and k > 0 and tr.m[k] < tr.m[k - 1] - 1e-12 and not tr.reset[k]
                    and prev > tr.m[k] + 1e-9)
        # P2 on the sent positions (a cap drop is a position step down, never up).
        if not cap_drop and not -t.r_dn - tol_v <= vs <= t.r_up + tol_v:
            rep.fail(f"{name} k={k}: P2 sent slope {vs:.4f}")
        if n >= 2:
            vs0 = (ys[n - 1] - ys[n - 2]) / DT
            curv = (vs - vs0) / DT
            jerk = None
            if n >= 3:
                vs00 = (ys[n - 2] - ys[n - 3]) / DT
                jerk = ((vs - vs0) - (vs0 - vs00)) / DT / DT
            within = abs(curv) <= a_lim + tol_a and (jerk is None or abs(jerk) <= j_lim + tol_j)
            # A window that contains a cut tick's slope (curvature: the cut tick and the next; jerk:
            # the cut tick and the next two) may exceed the band by that cut's own slope change Δv_c:
            # curvature by Δv_c/Δt, jerk by 2·Δv_c/Δt². The cut tick itself is judged by its bound.
            culprit = tr.exc[k] if cut[n] else None
            if culprit is None and not within:
                for d in (1, 2):
                    if n - d >= 2 and cut[n - d]:
                        kc = k - d
                        dv_c = max(abs((ys[n - d] - ys[n - d - 1]) - (ys[n - d - 1] - ys[n - d - 2])) / DT,
                                   abs(tr.v[kc] - tr.v[kc - 1]) if kc >= 1 else 0.0)
                        curv_ok = abs(curv) <= a_lim + (dv_c / DT if d == 1 else 0.0) + tol_a
                        jerk_ok = jerk is None or abs(jerk) <= j_lim + 2 * dv_c / DT ** 2 + tol_j
                        if curv_ok and jerk_ok:
                            within = True
                        break
            if cap_window(tr, k):
                within = True      # a cap drop's position step: windows containing it are judged by X3
            if cap_drop:
                # A position step down to the new cap; the slope is kept if it was falling (X3 never
                # stops a fall), so the state's own slope change stays within X3's bound.
                dvs = abs(tr.v[k] - tr.v[k - 1])
                if dvs > bnd[exc] + tol_v:   # X3 keeps a falling slope
                    rep.fail(f"{name} k={k}: {exc} at a cap drop changed the slope by {dvs:.3f} > {bnd[exc]:.3f}")
            elif not within and culprit is None:
                rep.fail(f"{name} k={k}: P3 sent curvature {curv:.3f} (<= {a_lim:.3f}) / jerk "
                         f"{jerk if jerk is None else round(jerk, 3)} (<= {j_lim:.3f})")
            elif not within and is_cut:
                prev_cap_drop = k > 1 and tr.m[k - 1] < tr.m[k - 2] - 1e-12 and ys[n - 2] > tr.m[k - 1] + 1e-9
                # After a cap's position step the sent slope has no meaningful previous value: the
                # state's slope change is judged instead.
                dv = abs(tr.v[k] - tr.v[k - 1]) if prev_cap_drop else abs(vs - vs0)
                rep.cuts[exc] += 1
                rep.worst[exc] = max(rep.worst[exc], dv)
                if dv > bnd[exc] + tol_v:
                    rep.fail(f"{name} k={k}: {exc} slope change {dv:.3f} > bound {bnd[exc]:.3f}")
        # Domains: X2, X3 and X4 only while an unforeseeable event is pending (round 11; X5's stop is checked
        # against the line ahead and 0 W by safe braking like any step). On every cut tick, also one whose sent samples stay
        # inside the band (round 12: an X4 at rest was not tested).
        if is_cut and not tr.unforeseen[k]:
            rep.fail(f"{name} k={k}: {exc} outside its domain (no unforeseeable event pending)")
        # P5: a step that rises never ends more than EPS above the line.
        if y > r + EPS + TOL and y > prev + TOL:
            rep.fail(f"{name} k={k}: P5 rose to above the line y={y:.3f} R={r:.3f}")
        # P6: the excess grows only on a tick where the line falls; 0 <= y <= M.
        if k > 0 and not tr.reset[k]:
            e0, e1 = max(0.0, prev - tr.r[k - 1] - EPS), max(0.0, y - r - EPS)
            if e1 > e0 + TOL and not tr.fell[k]:
                rep.fail(f"{name} k={k}: P6 excess grew without a falling line ({e0:.3f}->{e1:.3f})")
        if y < -TOL or y > m + TOL:
            rep.fail(f"{name} k={k}: y={y:.3f} outside [0, M={m}]")
        if tr.held[k] and not exc:
            rep.fail(f"{name} k={k}: X5 without its tag")
        if exc == "X4" and (tr.v[k] < -TOL or tr.a[k] < -TOL):
            rep.fail(f"{name} k={k}: X4 left a falling slope at 0 W")
    check_landing(tr, t, rep, name)
    check_below(tr, t, rep, name)
    check_fall_lag(tr, t, rep, name)
    check_above(tr, t, rep, name)
    check_state(tr, t, rep, name)
    check_cap_floor(tr, t, rep, name)
    check_recovery(tr, t, rep, name)
    check_held(tr, t, rep, name)
    check_status(tr, rep, name)


# ---------------------------------------------------------------- the port's generator (round 18, fix round 1)

M64 = (1 << 64) - 1

class SplitMix:
    """The Rust harness's splitmix64 (#620, slew/tests/harness.rs `Rng`): `random()` is its `next_f64`."""
    def __init__(self, seed): self.s = seed & M64
    def random(self):
        self.s = (self.s + 0x9E3779B97F4A7C15) & M64
        z = self.s
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & M64
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & M64
        z ^= z >> 31
        return (z >> 11) / float(1 << 53)
    def uniform(self, lo, hi): return lo + (hi - lo) * self.random()
    def below(self, n): return min(int(self.random() * n), n - 1)
    def pick(self, xs): return xs[self.below(len(xs))]

def rround(x):  # Rust f64::round: half away from zero
    return math.floor(abs(x) + 0.5) * (1 if x >= 0 else -1)

def port_plan(seed: int):
    """Round 18 (fix round 1): the port's random plan for a proptest seed (#620, slew/tests/props.rs `plan_from`), so the
    port's own repros run in the model: (tuning, blocks, events, origin, cap). (Rounds 18's fault injection drew SplitMix
    numbers from the same seed; round 19 has no refusals to inject.)"""
    rng = SplitMix(seed)
    grid = [Tuning(r, f, e) for r in (5, 8, 10, 15, 20, 30, 40, 50) for f in (1.0, 1.25, 1.5, 2.0, 3.0, 4.0)
            for e in (1.0, 1.5, 2.0, 2.75, 3.0, 4.0) if r * f >= 20.0]
    t = rng.pick(grid)
    ticks_of = lambda secs: int(rround(secs / DT))
    steady = lambda w, secs: Block(ticks_of(secs), w, w)
    ramp = lambda a, b, secs: Block(ticks_of(secs), a, b)
    rise_ease = t.rise * t.ease
    blocks = []
    w = rround(rng.uniform(0.0, 500.0) * 4.0) / 4.0
    for _ in range(2 + rng.below(7)):
        secs = rng.pick([0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0])
        kind = rng.random()
        if kind < 0.45:
            pick = rng.random()
            if pick < 0.4:
                sign = rng.pick([-1.0, 1.0])
                w = max(w + sign * rise_ease * rng.pick([1.0, 2.0, 3.0, 0.5]), 0.0)
            elif pick < 0.7:
                w = rround(rng.uniform(0.0, 600.0) * 4.0) / 4.0
            else:
                w = rng.uniform(0.0, 600.0)
            blocks.append(steady(w, secs))
        else:
            start = w if rng.random() < 0.6 else rng.uniform(0.0, 600.0)
            slope = rng.uniform(-t.r_dn, t.r_up) if kind < 0.8 else rng.pick([-1.0, 1.0]) * rng.uniform(t.r_up, 3.0 * t.r_dn)
            end = max(start + slope * secs, 0.0)
            n = ramp(start, end, secs).ticks
            if n >= 3 and rng.random() < 0.35:
                cuts = sorted(set([1 + rng.below(n - 1), 1 + rng.below(n - 1)]))
                pts = [0] + cuts + [n]
                vals = []
                for i, p in enumerate(pts):
                    v = start + (end - start) * p / n
                    vals.append(v if i == 0 or i == len(pts) - 1 else v + rng.uniform(-1e-12, 1e-12))
                for i in range(len(pts) - 1):
                    blocks.append(Block(pts[i + 1] - pts[i], vals[i], vals[i + 1]))
            else:
                blocks.append(ramp(start, end, secs))
            w = end
    extra = rng.random()
    if extra < 0.25:
        hi = rng.uniform(800.0, 1500.0)
        low = 0.0 if rng.random() < 0.5 else rng.uniform(0.0, 400.0)
        at = rng.below(len(blocks) + 1)
        ins = [steady(hi, rng.pick([1.0, 2.0, 4.0, 8.0])), ramp(hi, low, rng.pick([0.25, 0.5, 1.0])),
               steady(low, rng.pick([5.0, 15.0, 30.0]))]
        blocks[at:at] = ins
    elif extra < 0.45:
        at = rng.below(len(blocks) + 1)
        top = rng.uniform(50.0, 500.0)
        ins = [steady(0.0, rng.pick([1.0, 5.0])), ramp(0.0, top, rng.pick([0.25, 1.0, 5.0, 20.0])),
               steady(top, rng.pick([5.0, 15.0]))]
        blocks[at:at] = ins
    n = sum(b.ticks for b in blocks)
    events = []
    for _ in range(rng.below(4)):
        kind = rng.pick(["offset", "cap", "skip", "engage"])
        value = {"offset": None, "cap": None, "skip": 0.0, "engage": None}[kind]
        if kind == "offset": value = rng.pick([0.9, 0.95, 1.05, 1.1])
        elif kind == "cap": value = rng.uniform(150.0, 700.0)
        elif kind == "engage": value = rng.uniform(0.0, 400.0)
        events.append(Event(rng.below(max(n, 1)), kind, value))
    origin = rng.uniform(0.0, 300.0) if rng.random() < 0.3 else None
    m0 = 2000.0 if rng.random() < 0.5 else rng.uniform(200.0, 800.0)
    return t, blocks, events, origin, m0


def seeded_plan(seed: int, idx: int):
    """randoms()' plan idx for a seed: (tuning, blocks, events, origin, cap)."""
    rng = random.Random(seed)
    for _ in range(idx + 1):
        t = rng.choice(GRID)
        blocks, events = random_plan_v7(rng, t)
        origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
        m0 = rng.choice([2000.0, rng.uniform(200, 800)])
    return t, blocks, events, origin, m0


def steady(w, secs):
    return Block(int(round(secs / DT)), w, w)


def ramp(a, b, secs):
    return Block(int(round(secs / DT)), a, b)


def land_time(tr: Trace, after: int = 0):
    for k in range(len(tr.on) - 1, -1, -1):
        if not tr.on[k]:
            return (k + 1 - after) * DT if k + 1 < len(tr.on) else None
    return 0.0


def excluded_seconds(tr: Trace, lo: int, hi: int) -> int:
    return sum(1 for sec in range(lo // 4, hi // 4) if any(tr.settle[sec * 4:(sec + 1) * 4]))


def tables(rep: Report, report: bool) -> dict:
    q = {}
    for a, b in ((150, 170), (137, 220), (100, 250), (100, 400)):
        up, dn = run([steady(a, 5), steady(b, 60)]), run([steady(b, 5), steady(a, 60)])
        check(up, DEFAULT, rep, f"rise {a}->{b}", a)
        check(dn, DEFAULT, rep, f"fall {b}->{a}", b)
        q[f"jump {b - a} W rising / falling"] = (land_time(up, 20), land_time(dn, 20))
    q["engagement 0->137 / 0->250 W"] = (land_time(run([steady(137, 60)], origin=0.0)),
                                         land_time(run([steady(250, 60)], origin=0.0)))
    q["owner's case: ramp 100->180/60 s into 220 W, lands after the boundary"] = land_time(
        run([steady(100, 10), ramp(100, 180, 60), steady(220, 60)]), 280)
    for name, p in (("steep 100->400 W over 10 s", [steady(100, 5), ramp(100, 400, 10), steady(400, 30)]),
                    ("steep 400->100 W over 5 s", [steady(400, 5), ramp(400, 100, 5), steady(100, 30)])):
        tr = run(p)
        check(tr, DEFAULT, rep, name, tr.r[0])
        q[name + ": lands after its start, v range"] = (land_time(tr, 20), round(min(tr.v), 3), round(max(tr.v), 3))
    for tt in (DEFAULT, Tuning(50, 1.0, 1.0)):
        q[f"first second of an engagement 0->400 W, rise {tt.rise} ease {tt.ease}"] = round(
            run([steady(400, 30)], t=tt, origin=0.0).y[3], 3)
    ramps = {}
    for a, b, secs in ((100, 400, 60), (50, 150, 30), (300, 100, 60), (100, 400, 120), (100, 300, 10),
                       (300, 100, 5)):
        tr = run([steady(a, 10), ramp(a, b, secs), steady(b, 15)])
        check(tr, DEFAULT, rep, f"ramp {a}->{b}/{secs}", a)
        ramps[f"{a}->{b} W over {secs} s ({abs(b - a) / secs:g} W/s)"] = (
            sum(1 for o in tr.on if not o), excluded_seconds(tr, 0, len(tr.y)),
            round(max(r - y for r, y in zip(tr.r, tr.y)), 2), round(max(y - r for r, y in zip(tr.r, tr.y)), 3))
    cases = {
        "skip 100->112 W": run([steady(100, 10), steady(112, 10), steady(112, 20)], [Event(44, "skip")]),
        "skip 300->250 W": run([steady(300, 10), steady(250, 10), steady(250, 20)], [Event(44, "skip")]),
        "skip mid-rise 100->400 W into 150 W": run([steady(100, 5), steady(400, 20), steady(150, 20)],
                                                  [Event(28, "skip")]),
        "engage at 260 W on a -20 W/s ramp": run([steady(300, 5), ramp(300, 100, 10), steady(100, 30)],
                                                [Event(28, "engage", 260.0)]),
        "5 s at 400 W, then 150 W": run([steady(100, 10), steady(400, 5), steady(150, 30)]),
        "3 s at 400 W, then 100 W": run([steady(100, 10), steady(400, 3), steady(100, 30)]),
        "ramp at exactly 20 W/s, both corners": run([steady(100, 10), ramp(100, 300, 10), steady(300, 20)]),
        "manual -10 % mid-rise": run([steady(100, 5), steady(400, 30)], [Event(30, "offset", 0.9)]),
        "cap drops to 250 W mid-rise": run([steady(100, 5), steady(400, 30)], [Event(34, "cap", 250.0)]),
    }
    for name, tr in cases.items():
        check(tr, DEFAULT, rep, name, tr.r[0])
    short = {}
    for tt, tag in ((DEFAULT, "defaults"), (Tuning(50, 4.0, 1.0), "fastest")):
        for name, on_s in (("30/30", 30), ("15/15", 15)):
            tr = run([b for _ in range(6) for b in (steady(100, on_s), steady(400, on_s))] + [steady(100, 30)], t=tt)
            check(tr, tt, rep, f"{name} {tag}", 100)
            n = int(on_s / DT)
            seg = tr.y[9 * n:10 * n]
            short[f"{tag} {name}"] = (round(max(seg)), round(sum(seg) / len(seg)))
        tr = run([steady(100, 10), steady(600, 5), steady(100, 20)], t=tt)
        check(tr, tt, rep, f"5 s at 600 {tag}", 100)
        short[f"{tag} 5 s at 600 W after 100 W"] = (round(max(tr.y)), None)
    # The figures ADR-0002 §7.10 quotes: a change to any rule that moves one must amend the ADR.
    got = {
        "rise 300 W": q["jump 300 W rising / falling"][0], "fall 300 W": q["jump 300 W rising / falling"][1],
        "rise 83 W": q["jump 83 W rising / falling"][0], "fall 83 W": q["jump 83 W rising / falling"][1],
        "engage 137": q["engagement 0->137 / 0->250 W"][0], "engage 250": q["engagement 0->137 / 0->250 W"][1],
        "owner": q["owner's case: ramp 100->180/60 s into 220 W, lands after the boundary"],
        "steep up": q["steep 100->400 W over 10 s: lands after its start, v range"][0],
        "steep down": q["steep 400->100 W over 5 s: lands after its start, v range"][0],
        "ramp 5 W/s off-line": ramps["100->400 W over 60 s (5 W/s)"][0],
        "ramp 5 W/s excluded": ramps["100->400 W over 60 s (5 W/s)"][1],
        "ramp 3.3 W/s fall off-line": ramps["300->100 W over 60 s (3.33333 W/s)"][0],
        "ramp 2.5 W/s excluded": ramps["100->400 W over 120 s (2.5 W/s)"][1],
        "skip 300->250 lands": land_time(cases["skip 300->250 W"]),
        "hold-above case lands": None,
        "15/15 peak": short["defaults 15/15"][0], "15/15 mean": short["defaults 15/15"][1],
        "30/30 mean": short["defaults 30/30"][1],
    }
    got.pop("hold-above case lands")
    want = {"rise 300 W": 16.25, "fall 300 W": 9.75, "rise 83 W": 5.5, "fall 83 W": 4.5, "engage 137": 8.25,
            "engage 250": 13.75, "owner": 3.25, "steep up": 16.5, "steep down": 10.0,
            "ramp 5 W/s off-line": 6, "ramp 5 W/s excluded": 2, "ramp 3.3 W/s fall off-line": 0,
            "ramp 2.5 W/s excluded": 1, "skip 300->250 lands": 13.75, "15/15 peak": 360, "15/15 mean": 232,
            "30/30 mean": 316}
    for key, w in want.items():
        if got[key] is None or abs(got[key] - w) > 1e-9:
            rep.fail(f"quoted: {key}: model {got[key]}, ADR {w}")
    if report:
        print("Durations and figures (defaults unless named):")
        for k, v in q.items():
            print(f"  {k}: {v}")
        print("Ramps within the rates, entered from an equal target (defaults):"
              " off-line ticks, excluded s, max R - y W, max y - R W")
        for k, v in ramps.items():
            print(f"  {k}: {v}")
        print("Falsifier cases (defaults): max y - R, max R - y, on the line after, cuts, max |v|, max |a|")
        for name, tr in cases.items():
            print(f"  {name}: {max(y - r for y, r in zip(tr.y, tr.r)):.2f} W, {max(r - y for y, r in zip(tr.y, tr.r)):.2f} W,"
                  f" {land_time(tr)} s, {sorted(set(e for e in tr.exc if e))},"
                  f" {max(map(abs, tr.v)):.2f} W/s, {max(map(abs, tr.a)):.2f} W/s²")
        print("Short intervals (the 5th rep's hard block): peak, mean")
        for k, v in short.items():
            print(f"  {k}: {v}")
    return {"q": q, "ramps": ramps, "short": short}


def corners(rep: Report, report: bool):
    plans = [
        [steady(100, 5), steady(400, 60), steady(100, 60)],
        [steady(100, 5), ramp(100, 400, 30), steady(400, 10), ramp(400, 100, 15), steady(100, 30)],
        [steady(100, 5), ramp(100, 400, 5), steady(400, 30), ramp(400, 100, 2), steady(100, 30)],
        [b for _ in range(5) for b in (steady(100, 15), steady(400, 15))],
        [steady(300, 5), ramp(300, 100, 10), steady(100, 20)],
    ]
    n = 0
    for t in CORNERS:
        for i, p in enumerate(plans):
            for origin in (None, 0.0):
                tr = run(p, t=t, origin=origin)
                check(tr, t, rep, f"corner {t} plan {i} origin {origin}", tr.r[0] if origin is None else 0.0)
                n += 1
    if report:
        print(f"Bounds corners: {len(CORNERS)} tunings x {len(plans)} plans x (on the line, engaged from 0 W): {n} runs")


GOLDEN_PLANS = {
    # X5 (round 19: the input layer's hold, rounds 13-18's degraded plans): an offset not a number mid-landing, to the
    # end (the closed-form stop, then a hold), or for 20 ticks (then D5's landing).
    "X5 mid-rise from tick 30, 100 -> 400 W, defaults": (DEFAULT, [steady(100, 5), steady(400, 40)],
                                                         [Event(30, "offset", 1.02)] + nan_window(30, None), None),
    "X5 mid-fall from tick 26, 400 -> 100 W, (50, x4, 4)": (Tuning(50, 4.0, 4.0), [steady(400, 5), steady(100, 40)],
                                                            [Event(26, "offset", 0.98)] + nan_window(26, None), None),
    "X5 ticks 40..59 mid-fall, 600 -> 100 W, (5, x4, 4)": (Tuning(5, 4.0, 4.0), [steady(600, 5), steady(100, 60)],
                                                           [Event(40, "offset", 0.98)] + nan_window(40, 20, 0.98), None),
    # name: (tuning, blocks, events, origin)
    "ramp 100->400 W over 60 s": (DEFAULT, [steady(100, 10), ramp(100, 400, 60), steady(400, 15)], [], None),
    "fall 300->100 W over 60 s": (DEFAULT, [steady(300, 10), ramp(300, 100, 60), steady(100, 15)], [], None),
    "ramp at the rate 100->300 W over 10 s": (DEFAULT, [steady(100, 10), ramp(100, 300, 10), steady(300, 20)], [], None),
    "steep 100->400 W over 10 s": (DEFAULT, [steady(100, 5), ramp(100, 400, 10), steady(400, 30)], [], None),
    "steep 400->100 W over 5 s": (DEFAULT, [steady(400, 5), ramp(400, 100, 5), steady(100, 30)], [], None),
    "steep rise behind a fall": (DEFAULT, [steady(300, 5), steady(250, 2), ramp(250, 450, 5), steady(450, 20)], [], None),
    "jump 100->400 W": (DEFAULT, [steady(100, 5), steady(400, 30)], [], None),
    "jump 400->100 W": (DEFAULT, [steady(400, 5), steady(100, 30)], [], None),
    "5 s at 400 W then 150 W": (DEFAULT, [steady(100, 10), steady(400, 5), steady(150, 30)], [], None),
    "ramp 37 -> 49.5 W/s (50, x2, 1)": (Tuning(50, 2.0, 1.0), [steady(100, 10), ramp(100, 840, 20),
                                       ramp(840, 1087.5, 5), steady(1087.5, 10)], [], None),
    "rise into a falling ramp (15, x2, 2)": (Tuning(15, 2.0, 2.0), [steady(100, 5), ramp(100, 160, 6),
                                             ramp(160, 130, 6), steady(130, 15)], [], None),
    "engagement 0->250 W": (DEFAULT, [steady(250, 30)], [], 0.0),
    "engagement above a rising ramp (50, x1.5, 1)": (Tuning(50, 1.5, 1.0), [ramp(8.8, 182.1, 5), steady(182.1, 10)],
                                                     [], 61.5),
    "cap drop mid-fall": (DEFAULT, [steady(400, 10), steady(100, 30)], [Event(52, "cap", 250.0)], None),
    "skip mid-rise": (DEFAULT, [steady(100, 5), steady(400, 20), steady(150, 20)], [Event(28, "skip")], None),
    # The lead's timing (a lead started early freezes a command still converging on the line):
    "fall -171.8 then -145.7 W/s (50, x4, 1.5)": (Tuning(50, 4.0, 1.5), [steady(500, 5),
        ramp(500, 500 - 171.75976976761186 * 3, 3), ramp(500 - 171.75976976761186 * 3,
        500 - 171.75976976761186 * 3 - 145.65991569843064 * 4, 4),
        steady(500 - 171.75976976761186 * 3 - 145.65991569843064 * 4, 10)], [], None),
    "engaged on a short fall (40, x1.25, 2.75)": (Tuning(40, 1.25, 2.75), [steady(500, 5),
        ramp(500, 500 - 46.284533925877284, 1), steady(500 - 46.284533925877284, 14)], [], 525.9131080243571),
    # The chase counts on-the-line as behind: engaged 0.3 W above a line steeper than the rate.
    "engaged just above a steep rise": (DEFAULT, [ramp(200, 500, 10), steady(500, 20)], [], 200.3),
    "engaged just below a steep fall (50, x4, 1)": (Tuning(50, 4.0, 1.0),
        [ramp(397.2659764981054, 397.2659764981054 - 311.27094022554127 * 2, 2),
         steady(max(0.0, 397.2659764981054 - 311.27094022554127 * 2), 15)], [], 397.2659764981054 - 0.2623860099003067),
    # The hold of step 5 at its threshold: engaged 0.98 W above a gentle rise (between ε and 2ε).
    "engaged 0.98 W above a gentle rise (8, x3, 1)": (Tuning(8, 3.0, 1.0),
        [ramp(341.2837804924229, 341.2837804924229 + 3.1758414224402975 * 5, 5),
         steady(341.2837804924229 + 3.1758414224402975 * 5, 15)], [], 341.2837804924229 + 0.9831520533996803),
    # A real vertex between near-equal slopes (8e-4 relative, far above SLOPE_TOL): it is re-planned.
    "ramp 5 -> 5.004 W/s": (DEFAULT, [steady(100, 5), ramp(100, 250, 30), ramp(250, 250 + 5.004 * 60, 60),
                                      steady(250 + 5.004 * 60, 10)], [], None),
    # A vertex between slopes 8e-4 apart early, at a high value: the frame keys differ by ~4e-5
    # relative, far above the key tolerance (1e-9): it must be re-planned.
    "ramp 5 -> 5.004 W/s at 1000 W": (DEFAULT, [steady(1000, 5), ramp(1000, 1025, 5), ramp(1025, 1025 + 5.004 * 60, 60),
                                                steady(1025 + 5.004 * 60, 10)], [], None),
    # The same near-equal vertex while a landing is still in flight: the frame keys differ by
    # ~1e-4 relative, and only a re-plan follows the new slope from the landing's state.
    "jump onto a ramp that bends 5 -> 5.004 W/s mid-landing": (DEFAULT, [steady(940, 5), ramp(1000, 1002.5, 0.5),
        ramp(1002.5, 1002.5 + 5.004 * 20, 20), steady(1002.5 + 5.004 * 20, 10)], [], None),
    # Clamp, then a drop within one tick: the clamped line jumps (a discontinuity, with its settle).
    "cap 250: 300 W, ramp to 150 W in 0.25 s": (DEFAULT, [steady(100, 5), steady(300, 10), ramp(300, 150, 0.25),
                                                       steady(150, 30)], [], None, dict(m0=250.0)),
    # X5 from a tick on to the end (rounds 13-18: a persistent refusal).
    "X5 from tick 60 mid-fall, then a jump up": (DEFAULT, [steady(400, 5), ramp(400, 300, 10), steady(500, 40)],
                                                 nan_window(60, None), None),
    "X5 from tick 100 mid-rise on a ramp": (DEFAULT, [steady(100, 5), ramp(100, 400, 60), steady(400, 20)],
                                           nan_window(100, None), None),
    "X5 from tick 26 while chasing a steep fall": (DEFAULT, [steady(500, 5), ramp(500, 100, 4), steady(100, 30)],
                                                  nan_window(26, None), None),
}
# The findings of the falsifiers of rounds 18 (PR #693) and 18's fix rounds (PR #712) as plain plans (tuning, blocks,
# events, origin, kw). Rounds 18 and later found them against Ruckig in the loop (a refused or slow answer, the twin's
# tighter limits, a degenerate frame, Ruckig's segfault); with no planning library they have nothing to refuse, and
# repros() holds each to every property with no cut where it has no event and never held (P8).
FINDINGS = {
    "PR #693 finding 1: a brake's tick, X2 at round 17 (30, x3, 1.5)": (
        Tuning(30, 3.0, 1.5), [Block(120, 573.1468849073444, 0.0), Block(2, 388.75, 388.75),
                               Block(16, 388.75, 233.2499999999994), Block(7, 233.2499999999994, 165.2187499999991),
                               Block(17, 165.2187499999991, 0.0), Block(4, 0.0, 0.0), Block(20, 0.0, 0.0)],
        [], None, dict(m0=471.0385022477104)),
    "PR #693 finding 1: a brake's tick, X4 at round 17 (15, x4, 3)": (
        Tuning(15, 4.0, 3.0), [Block(40, 224.0, 0.0), Block(4, 0.0, 0.684538790944913),
                               Block(8, 852.4764354272369, 852.4764354272369), Block(4, 852.4764354272369, 0.0),
                               Block(40, 0.0, 0.0)],
        [], None, {}),
    "PR #693 finding 2: a jump up while falling (10, x4, 1.5)": (
        Tuning(10, 4.0, 1.5), [Block(8, 392.25, 392.25), Block(8, 392.25, 374.774), Block(4, 374.774, 340.330),
                               Block(240, 347.830, 347.830), Block(2, 347.830, 299.738)],
        [], None, dict(m0=647.623)),
    # From round 18's 20 000-plan run of the twin answering (seed 18585), trimmed.
    "round 18: a landing onto M, X3 at round 18 (50, x1.5, 2), 18585+12602": (
        Tuning(50, 1.5, 2.0), [Block(8, 75.0, 36.51408651827683), Block(4, 1248.3279485702865, 1248.3279485702865),
                               Block(2, 1248.3279485702865, 0.0), Block(120, 0.0, 0.0), Block(240, 36.51408651827683, 0.0),
                               Block(240, 0.0, 2108.427508249026), Block(2, 2108.427508249026, 2133.0071857237167)],
        [Event(27, "engage", 215.08491013613659)], None, {}),
    "round 18: a ramp near r↑ (40, x1.25, 2), 18585+16175": (
        Tuning(40, 1.25, 2.0), [Block(8, 325.5, 325.5), Block(120, 544.1067856127271, 0.0), Block(60, 0.0, 73.336877797305),
                                Block(32, 1262.598270768813, 1262.598270768813), Block(4, 1262.598270768813, 39.81314370614384),
                                Block(60, 39.81314370614384, 39.81314370614384), Block(9, 423.95614841416784, 513.9160620017757),
                                Block(7, 513.9160620017757, 583.8848836810258), Block(4, 583.8848836810258, 623.8670674977413),
                                Block(40, 153.25, 153.25)],
        [], None, {}),
    "round 18: a ramp near r↓ (40, x1.25, 1), 18585+1882": (
        Tuning(40, 1.25, 1.0), [Block(4, 0.0, 0.0), Block(20, 0.0, 86.69795859499938), Block(20, 86.69795859499938, 86.69795859499938),
                                Block(120, 468.25, 348.6787409977853), Block(120, 563.6259588947523, 563.6259588947523),
                                Block(20, 48.00393773860583, 48.00393773860583), Block(1, 147.4584636016121, 147.4584636016121),
                                Block(2, 187.4584636016121, 187.4584636016121), Block(2, 187.4584636016121, 164.74085082646377),
                                Block(120, 599.9059047739407, 599.9059047739407)],
        [Event(120, "offset", 1.1), Event(235, "engage", 84.87717201898519), Event(295, "skip", 0.0)], None,
        dict(m0=576.8259894897612)),
}
GOLDEN_PLANS.update(FINDINGS)
# From `--golden` (round 19: regenerated, every plan plain or with its invalid input); a change to any rule that moves
# one of these traces fails.
GOLDEN = {
    'X5 mid-rise from tick 30, 100 -> 400 W, defaults': (25575.0, 160, 160),
    'X5 mid-fall from tick 26, 400 -> 100 W, (50, x4, 4)': (59470.3125, 160, 160),
    'X5 ticks 40..59 mid-fall, 600 -> 100 W, (5, x4, 4)': (79770.025, 157, 177),
    'ramp 100->400 W over 60 s': (87839.925566, 6, 6),
    'fall 300->100 W over 60 s': (66100.0, 0, 0),
    'ramp at the rate 100->300 W over 10 s': (35100.0, 45, 45),
    'steep 100->400 W over 10 s': (55650.0, 65, 65),
    'steep 400->100 W over 5 s': (28450.0, 39, 39),
    'steep rise behind a fall': (46706.662479, 63, 83),
    'jump 100->400 W': (39950.0, 65, 85),
    'jump 400->100 W': (26150.0, 39, 59),
    '5 s at 400 W then 150 W': (24675.396732, 27, 47),
    'ramp 37 -> 49.5 W/s (50, x2, 1)': (103768.044493, 29, 29),
    'rise into a falling ramp (15, x2, 2)': (16325.0, 14, 14),
    'engagement 0->250 W': (22875.0, 55, 75),
    'engagement above a rising ramp (50, x1.5, 1)': (9214.604031, 10, 21),
    'cap drop mid-fall': (32440.0, 30, 50),
    'skip mid-rise': (14775.0, 15, 35),
    'fall -171.8 then -145.7 W/s (50, x4, 1.5)': (13201.93955, 23, 43),
    'engaged on a short fall (40, x1.25, 2.75)': (37516.106689, 23, 29),
    'engaged just above a steep rise': (49669.341, 65, 66),
    'engaged just below a steep fall (50, x4, 1)': (3387.42123, 17, 37),
    'engaged 0.98 W above a gentle rise (8, x3, 1)': (28406.615467, 1, 21),
    'ramp 5 -> 5.004 W/s': (140803.204816, 6, 6),
    'ramp 5 -> 5.004 W/s at 1000 W': (375115.704816, 6, 6),
    'jump onto a ramp that bends 5 -> 5.004 W/s mid-landing': (148302.450899, 22, 42),
    'cap 250: 300 W, ramp to 150 W in 0.25 s': (28541.515139, 55, 81),
    'X5 from tick 60 mid-fall, then a jump up': (70450.0, 162, 162),
    'X5 from tick 100 mid-rise on a ramp': (62238.675566, 244, 244),
    'X5 from tick 26 while chasing a steep fall': (70884.375, 135, 135),
    "PR #693 finding 1: a brake's tick, X2 at round 17 (30, x3, 1.5)": (37087.727341, 34, 47),
    "PR #693 finding 1: a brake's tick, X4 at round 17 (15, x4, 3)": (5170.582089, 47, 67),
    'PR #693 finding 2: a jump up while falling (10, x4, 1.5)': (91831.115018, 13, 33),
    'round 18: a landing onto M, X3 at round 18 (50, x1.5, 2), 18585+12602': (262417.944402, 65, 109),
    'round 18: a ramp near r↑ (40, x1.25, 2), 18585+16175': (58770.07223, 123, 183),
    'round 18: a ramp near r↓ (40, x1.25, 1), 18585+1882': (172289.010301, 166, 246),
    "PR #693 finding 1, the port's plan (50, x3, 1), seed 1996470693720483841": (61024.327947, 85, 171),
    "PR #693 finding 2, the port's plan (10, x4, 1.5), seed 4795051404215482607": (38265.30487, 13, 33),
    'fix 1: a slope at r↓ plus noise, then a skip (40, x3, 2), seed 105 plan 194': (450.949225, 18, 18),
    'fix 1: a slope at r↓ plus noise (40, x2, 1), seed 108 plan 2789': (35360.095351, 66, 126),
    "fix 1: the lead's handover on the velocity boundary (8, x3, 3), seed 1001 plan 4468": (30002.44409, 180, 248),
    'fix 2: the plan that segfaulted Ruckig 0.19.4 (50, x4, 2.75)': (12826.941452, 35, 55),
    'fix 2: a rising ramp 2.6e-4 W/s inside r↑, Ruckig refused 54 ticks at 047fe9f (50, x3, 4), band 504#1412': (120686.415555, 115, 115),
    'fix 2: a rising ramp 9.6e-5 W/s inside r↑, after a fall (50, x4, 2.75)': (27056.7437, 64, 64),
    'fix 2: a falling ramp 3.9e-4 W/s inside r↓, from an engagement (50, x4, 2.75)': (1548.735546, 12, 12),
    'f712c F1: a ramp 2e-4 W/s inside r↑ to 65 kW (50, x4, 2.75)': (170570914.278047, 5224, 5224),
    'f712c F2: 30 min of 20 s blocks, 300/150 W': (1585650.0, 2620, 4400),
    "f712c F3: the lead's capped velocity off the next slope (50, x1, 3)": (2832.68051, 19, 19),
    'f712c F4: ramps 1e-6 W/s apart, the defaults': (119309.690659, 10, 10),
    'f712c F5: a fall into a slope 1.5e-6 W/s away (5, x4, 4)': (106681.05466, 75, 75),
    'f712d: a 1-tick fall at 0.99·r↓ to 540.1 W, the defaults (63.5 W under at a2e60d27)': (174951.771909, 5, 5),
    'f712d: a 2-tick fall at 0.999·r↓ to 530.02 W, the defaults (sf2: 54 W under)': (173880.253196, 8, 8),
    'f712d: a 1-tick fall at 0.5·r↓, the defaults (34 W under in rounds 18 and 19)': (175747.5, 3, 3),
    'f712d: a 1-tick fall at 0.999·r↓ to 512.54 W (50, x3, 4) (sf6: down to 11.65 W)': (170281.714687, 14, 14),
    'f712d: a 2-tick fall to 474 W (40, x4, 4) (down to 8.2 W in rounds 18 and 19)': (164315.579125, 20, 20),
    'f712d: an 8-tick fall to 191.69 W, then 791.69 W (50, x4, 4) (138 W under in rounds 18 and 19)': (96289.667143, 83, 83),
    "f712d CAP31#3541: the same with a cap of 299.89 W at tick 113 (X3's floor, 18.64 W, rounds 18 and 19)": (84456.693268, 37, 57),
    'fix round 1: the ramp pair 75 -> -37 W/s (50, x1, 4) (a rise braking into a lead, 10 W under)': (260219.520662, 63, 63),
    'f712e: a ramp 1000 -> 240 W at 0.95·r↓, the defaults (26.08 W above, 16.75 s off at 9c252603)': (257980.0, 14, 14),
    'f712e: a ramp at -30 W/s (30, x2, 3) (13.2 W above, 5.5 s off at 9c252603)': (296300.0, 14, 14),
    'f712e: a jump up onto a ramp at 0.99·r↓ (20, x1, 2) (20.75 s off at 9c252603)': (35828.1504, 9, 29),
    'f712e: a 10-s ramp 550 -> 352 W (20, x1, 2) (10.75 s off at 9c252603)': (246939.0, 6, 6),
    'f712e b1: a 1-tick fall to 545 W, 2 s held, then a 1-s fall to 450 W, the defaults (11.8 W under the held line)': (167794.705831, 22, 22),
    'fix round 2: a held level 2 s before a jump down to 0 W (40, x4, 4) (284 W under it with the floor past the jump)': (104525.688508, 64, 84),
    'fix round 2: a reversal 25 -> -44.43 W/s (50, x1, 2) (39.5 W above while the brake probe judged its rest)': (33866.573202, 20, 20),
    'f712f B1: a 1-tick step to 998 W, 1 s held, a fall at 0.95·r↓, the defaults (44.85 W above, 22 s at 9fc7d70e)': (262380.862466, 18, 18),
    'f712f B1: a 1-tick step to 1492.5 W, 0.5 s held, a fall at 0.9·r↓ (30, x2, 2.75) (its worst)': (149705.323133, 30, 30),
    'f712f B2: a 1-tick step to 980 W, 2 s held, a fall at 0.95·r↓, the defaults (70.09 W above, 24 s, in every model)': (261333.235804, 20, 20),
    'f712f N1: a 1-s rise to 515 W, then a fall to 420 W (50, x1, 2) (the stall mid-fall)': (152985.196599, 14, 14),
    'fix round 3: a rise at r↑ into a fall at 0.99·r↓ (50, x1, 2) (48.5 W above at 9fc7d70e and round 18)': (127372.995394, 23, 23),
    'fix round 3: a 1-s rise into a fall at 0.7·r↓, the defaults (14 W above in a prototype probing the landing only while rising)': (135310.047924, 14, 14),
    "fix round 3: a 3-s rise at 0.3·r↑ into a fall at 0.3·r↓ (30, x2, 2.75) (4.6 W above: the stop's peak unled)": (159156.56747, 18, 18),
    'fix round 3: a lead started from a line beyond the rates, continued (8, x4, 3), v7 seed 7 plan 64': (122597.0192, 447, 467),
    "fix round 3: a falling state's floor raised after the line jumped up (40, x4, 1), v7 seed 8 plan 179": (80453.861568, 48, 88),
    'fix round 3: a fallback dropped at an offset (15, x4, 4), seed 1001 plan 2521': (77364.928031, 110, 130),
    "fix round 3: a skip's new piece is no planned jump (20, x4, 1.5), seed 1005 plan 4020": (58075.526064, 92, 123),
    'f712g 1: a chase into short falls, a lead due while the brake runs (30, x2, 2.75) (9.38 W above at bf00b2ad)': (1051.547516, 23, 23),
    'f712g 2: a step up still landing when a step down comes, the defaults (X2 with no event at bf00b2ad)': (18145.400194, 22, 22),
    'fix round 4: a 10-s rise at r↑ into a fall at 0.7·r↓ (50, x4, 4) (125.68 W above at bf00b2ad, P10 tier a)': (120044.651065, 81, 81),
    'fix round 4: a 10-s rise at r↑ into a fall at 0.95·r↓ (5, x4, 4) (39.09 W above at bf00b2ad, P10 tier a)': (176349.743512, 91, 91),
    "fix round 4: a fall beyond r↓ easing into one at 0.3·r↓, the defaults (P10 tier a's lead from a chase)": (215522.879795, 39, 39),
    'fix round 4: a line brake past its piece dives to 0 W (30, x4, 2), seed 1001 plan 9423': (7283.762507, 63, 128),
    'fix round 4: the stop stands in after a jump onto a fall not seen before (23, x4, 3.75), all-tunings seed 166 plan 2214': (41817.423871, 163, 196),
    "fix round 4: a 2-tick fall's line, ended, not taken for changed (26, x1, 1.5), the chase family": (3292.096129, 27, 27),
    "round 9: a 10-s fall at 1.5·r↓ easing into one at 0.3·r↓, the defaults (the lead's timing from a chase)": (201051.451224, 80, 80),
    "round 10: a fall steepening (8, x2.5, 2.5) after an offset, the floor's window ended at its vertex, guard 9001#875": (65862.53486, 48, 88),
    "round 10: a fall into a 1-tick chased fall (10, x2.75, 1.25), the floor's window ended at its vertex, guard 9001#901": (100475.178911, 48, 48),
    "round 10: a fall steepening (15, x3.75, 2.75), the floor's window ended at its vertex, guard 9001#906": (67458.049246, 36, 36),
    'round 10: #813: a chased 1-s rise between falls (11, x2, 2), no lead into the fall from below it, guard 9001#942': (58705.394883, 62, 82),
    "round 10: #813: a lead after a jump down onto a slight fall to 0 W (42, x3.5, 2.5), P10b's reference under 0 W, guard 9001#1203": (11588.188644, 52, 85),
    "round 10: a fall into a 1-tick chased fall (11, x3.0, 1.25), the floor's window ended at its vertex, guard 9001#5849": (150510.008892, 11, 11),
    "round 10: a fall into a chased fall easing out (8, x3.0, 2.0), the floor's window ended at its vertex, rand 585#515": (389065.174126, 693, 693),
    "round 10: a chased rise entered by a jump, then a fall (30, x1.25, 1.0): P10's chase anchored across the jump, rand 585#792": (80448.418005, 54, 99),
    "round 10: a slow fall into a 393 W jump down (30, x1, 2), the floor's window ended before the jump, rand 585#848": (336376.057251, 234, 318),
    "round 10: a slow fall into a jump down (30, x3.0, 2.0), the floor's window ended before the jump, rand 585#1045": (66734.032933, 165, 228),
    "round 10: a chased rise entered by a jump, then a fall (15, x2.0, 1.5): P10's chase anchored across the jump, rand 585#1877": (27130.534594, 109, 144),
    "round 10: a 1-tick chased fall through the cap (30, x1.25, 1.0): P10's chase reference started on the line under the cap, rand 7#1814": (71951.475781, 13, 29),
    "round 10: a chased fall through the cap at the plan's start (40, x2.0, 3.0): P10's chase reference started on the line under the cap, rand 586#1470": (80516.992346, 169, 226),
    "round 10: a steep fall's jump down onto a slow fall (37, x2.0, 1.75): tier a's jump reference bottoms under P9's envelope, all-tunings 166#1501": (194810.991967, 76, 136),
    "round 10: a chased rise into a fall, a jump down 20 ticks on (8, x2.75, 3.5): the floor's window crossed it from a rising state, all-tunings 166#3262": (14088.508338, 128, 158),
    "round 10: the step family's 8-tick step (20, x2, 1.5), cf 0.95, bf 6: a step that ends higher probed as falling is cut by X2 with no event (fix round 4's rule removed, 65 sweep plans)": (19467.652024, 20, 20),
    'round 10: a jump up to 1459 W and a 1-tick fall to 156 W (10, x3, 3): a fallback onto an ended piece taken for one an event changed, cut by X2 with no event, rand 9#1638': (25543.021091, 34, 34),
    'planned fall #29, offset not a number 29..68': (86713.147774, 103, 123),
    'planned fall #202, offset not a number 35..74': (45390.863494, 52, 72),
    'planned fall #358, offset not a number 65..67': (67638.284897, 74, 94),
    'random 56000+87 (the lead from a moving state)': (164192.293885, 120, 160),
}


def constants(rep: Report, report: bool):
    """The tolerances #620 must match, at their boundaries: SLOPE_TOL (collinear lines merge at a
    relative slope difference of 0.5e-9, not at 2e-9) and VALUE_TOL (pieces 1e-7 W apart merge,
    1e-5 W apart do not). And ramp_bound's rules, at the defaults, from its formula (round 14)."""
    # ramp_bound: the real closing rates (finite as s -> 0±, the held line's rates at s = 0), and the slower rate where
    # the catch-up's direction is not known: 2 W below a line falling at 15 W/s, at rest (the relative slope may carry
    # the command past the line, then it comes down at r↓ + s).
    t = DEFAULT
    over = lambda s, r: abs(s) * (abs(s) / t.a_max + t.a_max / t.j_max) / 2 / r + abs(s) / t.a_max + t.a_max / t.j_max
    for s in (1e-9, -1e-9, 0.17, -2.0):
        b = ramp_bound(t, -100.0, s, 0.0, s)
        want = 100.0 / (t.r_dn + s) + (over(s, t.r_up - s) if s > 0 else 0.0) + t.ease * (1 + t.factor) / 2 + 0.75
        if not math.isfinite(b) or abs(b - want) > 1e-9:
            rep.fail(f"constants: ramp_bound from above at slope {s} W/s: {b} s, expected {want} s (r↓ + s)")
        b = ramp_bound(t, 100.0, s, 0.0, s)
        want = 100.0 / (t.r_up - s) + (over(s, t.r_dn + s) if s < 0 else 0.0) + t.ease * (1 + t.factor) / 2 + 0.75
        if not math.isfinite(b) or abs(b - want) > 1e-9:
            rep.fail(f"constants: ramp_bound from below at slope {s} W/s: {b} s, expected {want} s (r↑ − s)")
    # X3's bound (round 15) pinned from above too (f625k K11: doubling it survived): max(r↑, r↓) + a_max·Δt, the worst
    # case measured being exactly r↓ (a cap under a command falling at the full rate).
    for tb in [DEFAULT] + CORNERS:
        if abs(bounds(tb)["X3"] - (max(tb.r_up, tb.r_dn) + tb.a_max * DT)) > 1e-12:
            rep.fail(f"constants: X3's bound {bounds(tb)['X3']} at {tb}, expected max(r↑, r↓) + a_max·Δt")
    s, delta = -15.0, 2.0
    v = -s
    stop_t = v / t.a_max + t.a_max / t.j_max
    stop_d = v * stop_t / 2
    t_s = abs(s) / t.a_max + t.a_max / t.j_max
    want = ((delta + stop_d) / min(t.r_up - s, t.r_dn + s) + abs(s) * t_s / 2 / (t.r_dn + s) + t_s
            + t.ease * (1 + t.factor) / 2 + stop_t + 0.75)
    if abs(ramp_bound(t, delta, 0.0, 0.0, s) - want) > 1e-9:
        rep.fail(f"constants: ramp_bound, direction not known: {ramp_bound(t, delta, 0.0, 0.0, s)} s, expected {want} s"
                 " (the slower rate)")
    base = 7.0
    for rel, n_expected in ((0.5e-9, 1), (2e-9, 2)):
        s2 = base * (1 + rel)
        segs = segments([ramp(100, 100 + base * 10, 10), Block(40, 100 + base * 10, 100 + base * 10 + s2 * 10)],
                        0, 1.0, 1e9)
        if len(segs) != n_expected:
            rep.fail(f"constants: slopes {rel:g} apart give {len(segs)} pieces, expected {n_expected} (SLOPE_TOL 1e-9)")
    for gap, n_expected in ((1e-7, 1), (1e-5, 2)):
        segs = merge_collinear([Seg(0, 100.0, 0.0, 4, False), Seg(4, 100.0 + gap, 0.0, 4, True)])
        if len(segs) != n_expected:
            rep.fail(f"constants: flat pieces {gap:g} W apart give {len(segs)} pieces, expected {n_expected}"
                     f" (VALUE_TOL 1e-6 W)")
    # Round 7's survivors, pinned at their rules: the snap of a near-zero merged slope (SLOPE_TOL,
    # relative 1e-9: 1e-10 W/s snaps, 1e-8 W/s does not), the raw join (1e-9 W: a block 1e-7 W off
    # the previous end is a discontinuity, also after the clamp), and the merge after the clamp (a
    # ramp into the cap and a steeper ramp beyond it are one flat piece at M).
    for slope, flat in ((1e-10, True), (1e-8, False)):
        sg = segments([steady(100, 5), Block(400, 200.0, 200.0 + slope * 100), steady(300, 5)], 0, 1.0, 1e9)
        if len(sg) != 3:          # 100 W, the near-flat block and 300 W are three pieces (jumps between them)
            rep.fail(f"constants: the near-flat block of slope {slope:g} W/s between jumps gives {len(sg)} pieces,"
                     " expected 3 (a jump is never merged: VALUE_TOL)")
            continue
        got = sg[1].s == 0.0
        if got != flat:
            rep.fail(f"constants: a slope of {slope:g} W/s {'is not' if flat else 'is'} snapped to 0 (SLOPE_TOL 1e-9 relative)")
    sg = segments([steady(100, 5), steady(100 + 1e-4, 5)], 0, 1.0, 1e9)
    if len(sg) != 2 or sg[1].joined:
        rep.fail("constants: a block 1e-4 W off the previous end is not a discontinuity (raw join 1e-9 W)")
    sg = segments([steady(100, 5), ramp(100 + 1e-7, 150, 10), steady(150, 5)], 0, 1.0, 1e9)
    if len(sg) != 3 or sg[1].joined:
        rep.fail("constants: a ramp starting 1e-7 W off a held block reads as joined (the post-clamp join keeps the raw join)")
    sg = segments([steady(100, 5), ramp(100, 400, 10), ramp(400, 800, 5), steady(800, 5)], 0, 1.0, 250.0)
    if [(p.k0, p.r0, p.s) for p in sg].count((sg[-1].k0, 250.0, 0.0)) != 1 or len(sg) != 3:
        rep.fail(f"constants: the clamped ramps are not merged after the clamp: {[(p.k0, p.r0, p.s, p.n) for p in sg]}")
    # Round 12: the closed-form helpers on their own. profile_extrema against the profile sampled
    # densely (both roots of the slope in a segment, and the tail at constant slope).
    rng = random.Random(1212)
    for _ in range(3000):
        tt = rng.choice(GRID)
        y, v, a = rng.uniform(0, 500), rng.uniform(-tt.r_dn, tt.r_up), rng.uniform(-tt.a_max, tt.a_max)
        prof = slope_change(v, a, rng.choice([0.0, rng.uniform(-tt.r_dn, tt.r_up)]), tt)
        dur = sum(d for d, _ in prof)
        ys = [profile_at(y, v, a, prof, dur * i / 4000)[0] for i in range(4001)]
        lo, hi = profile_extrema(y, v, a, prof)
        if lo > min(ys) + 1e-6 or hi < max(ys) - 1e-6 or lo < min(ys) - 1e-3 or hi > max(ys) + 1e-3:
            rep.fail(f"constants: profile_extrema {lo:.6f}/{hi:.6f} against sampled {min(ys):.6f}/{max(ys):.6f} {tt} {(y, v, a)}")
            break
        if abs(profile_at(y, v, a, prof, dur)[0] - ys[-1]) > 1e-9 or abs(profile_at(y, v, a, prof, dur + 1)[0]
                                                                          - ys[-1] - profile_at(y, v, a, prof, dur)[1]) > 1e-6:
            rep.fail(f"constants: profile_at does not continue at constant slope after the profile {tt}")
            break
    # Round 19: the landing on its own. From random states the easer reaches (the slope, once the curvature is unwound,
    # within the rates) onto random displacements and frame rates (the rider's, a ramp's r↑ − s and r↓ + s, a lead's
    # cap, near-zero rates): it ends at the displacement, at rest, its slope within the frame's rates (or the state's
    # own unwound slope where that is beyond them), its curvature within a_max; from rest it is the time-optimal
    # rest-to-rest S-curve (Δ/r + r/a_max + a_max/j_max where it reaches the rate). The meet ends at rest on the
    # moving line. And, from the unwound state, the displacement is monotone in the peak beyond max(0, sgn·vu) (the
    # root's premise).
    rng = random.Random(1919)
    worst = 0.0
    for i in range(20000):
        tt = rng.choice(GRID)
        up = rng.choice([tt.r_up, tt.r_up * rng.uniform(1e-6, 1), rng.uniform(0, 2 * tt.r_up), 1e-9])
        dn = rng.choice([tt.r_dn, tt.r_dn * rng.uniform(1e-6, 1), rng.uniform(0, 2 * tt.r_dn), 1e-9])
        v, a = rng.uniform(-dn, up), rng.uniform(-tt.a_max, tt.a_max)
        vu = v + a * abs(a) / (2 * tt.j_max)
        if i % 2 or not -dn <= vu <= up:
            v, a = rng.choice([0.0, rng.uniform(-dn, up)]), 0.0
            vu = v
        d = rng.choice([rng.uniform(-600, 600), rng.uniform(-5, 5), rng.uniform(-1e-3, 1e-3), 0.0])
        segs = landing(v, a, d, up, dn, tt)
        x, dur = end_of(segs, v, a)
        _, ve, ae = profile_at(0.0, v, a, segs, dur)
        vlo, vhi = min(-dn, vu, v), max(up, vu, v)
        # Sampled over the profile, and over its first 2 hours densely (a cruise at a frame rate near 0 is longer than
        # any plan; its end is checked only where it is reached within 10⁶ s, since sampling it at t = 10¹² s keeps
        # no bits for the last phase).
        span = min(dur, 7200.0)
        vs = [profile_at(0.0, v, a, segs, q)[1] for q in [dur * i / 400 for i in range(401)] + [span * i / 400 for i in range(401)]]
        acc = [abs(profile_at(0.0, v, a, segs, q)[2]) for q in [dur * i / 400 for i in range(401)] + [span * i / 400 for i in range(401)]]
        if dur > 1e6:
            x, ve, ae, dur = d, 0.0, 0.0, 0.0
        worst = max(worst, abs(x - d))
        # (A cruise at a near-zero frame rate takes up to |x_s|/rate: at 10⁻⁹ W/s, 10¹⁰ s. Floating point in the slope,
        # about 10⁻¹⁴·|v|, then moves the end by that times the duration; the tolerance says so.)
        # (Sampling at t = dur after a cruise of dur seconds loses dur's last bits, about 4·10⁻¹⁶·dur s, so the end's
        # slope and curvature are off by j_max times that.)
        end_tol = 1e-6 + tt.j_max * 4e-16 * dur
        if (abs(x - d) > 1e-6 * max(1.0, abs(d)) + 1e-14 * max(1.0, abs(v)) * dur or abs(ve) > end_tol
                or abs(ae) > end_tol or min(vs) < vlo - 1e-6
                or max(vs) > vhi + 1e-6 or max(acc) > tt.a_max + 1e-6 or not math.isfinite(dur)):
            rep.fail(f"constants: landing {tt} from {(v, a)} by {d} within [-{dn}, {up}]: ends {x} at {(ve, ae)},"
                     f" slopes {min(vs):.6f}..{max(vs):.6f}, curvature {max(acc):.4f}")
            break
        if v == 0.0 and a == 0.0 and abs(d) > 1e-3:   # (from rest: the time-optimal S-curve)
            r = up if d > 0 else dn
            if abs(d) >= r * (r / tt.a_max + tt.a_max / tt.j_max) and r >= tt.a_max ** 2 / tt.j_max:
                want = abs(d) / r + r / tt.a_max + tt.a_max / tt.j_max
                if abs(dur - want) > 1e-6 * max(1.0, want):
                    rep.fail(f"constants: landing from rest {tt} by {d} at rate {r}: {dur} s, time-optimal {want} s")
                    break
        if i < 4000:
            sg = rng.choice([1.0, -1.0])
            lo_p, hi_p = max(0.0, sg * vu), (up if sg > 0 else dn)
            ps = sorted(rng.uniform(lo_p, hi_p) for _ in range(8)) if lo_p < hi_p else []
            xs = [sg * end_of(slope_change(v, a, sg * q, tt) + slope_change(sg * q, 0.0, 0.0, tt), v, a)[0] for q in ps]
            if any(x2 < x1 - 1e-9 * max(1.0, abs(x1)) for x1, x2 in zip(xs, xs[1:])):
                rep.fail(f"constants: the landing's displacement is not monotone in the peak beyond max(0, sgn·vu) {tt}"
                         f" {(v, a)}: {xs}")
                break
    worst_meet = 0.0
    for i in range(3000):
        tt = rng.choice(GRID)
        fs = rng.choice([1, -1]) * rng.uniform(1e-6, 0.999) * (tt.r_up if rng.random() < 0.5 else tt.r_dn)
        fs = max(min(fs, tt.r_up * 0.999), -tt.r_dn * 0.999)
        rel = (1 if fs > 0 else -1) * rng.choice([rng.uniform(0.5, 400), rng.uniform(0.5, 5)])
        v = rng.uniform(-tt.r_dn, tt.r_up) if rng.random() < 0.5 else 0.0
        a0 = rng.uniform(-tt.a_max, tt.a_max) if i % 2 else 0.0
        if not -tt.r_dn <= v + a0 * abs(a0) / (2 * tt.j_max) <= tt.r_up:
            a0 = 0.0
        pr = meet_profile(rel, v, a0, fs, tt.r_up, tt.r_dn, tt)
        if pr is None:
            continue
        p, ve, ae = pr.at_time(pr.duration)
        x_s, t_s = end_of(slope_change(v, a0, 0.0, tt), v, a0)
        stop_only = (rel + x_s - fs * t_s <= 0) if rel > 0 else False
        # From above it ends on the line (the root finder's 10⁻¹² relative); from below at or under it, by up to 10⁻³ W
        # (the root's lower side; near a fast-falling line the meet is tiny and T(D) steep in D, so the last ulp of D
        # moves the end by more): the line then comes down onto the command at rest.
        off = abs(p) > 1e-6 if rel > 0 else not -1e-3 * max(1.0, abs(rel)) <= p <= 1e-9
        if not stop_only:
            worst_meet = max(worst_meet, abs(p))
        if not stop_only and (off or abs(ve + fs) > 1e-6 or abs(ae) > 1e-6):
            rep.fail(f"constants: the meet {tt} from {rel:+.3f} W at {(v, a0)} onto {fs:.4f} W/s ends {p:.3g} W off"
                     f" the line, slope {ve + fs:.3g}")
            break
    # Round 19: the rules the closed form never needs on its own (its landings end on M and 0 W to well within
    # ROUND_SNAP, where Ruckig's ended 1 ulp outside), pinned directly. Step 8 snaps a state 1e-12 W above M or below
    # 0 W to the bound without a cut; safe braking refuses a stop that passes M by 1e-7 W (more than ROUND_SNAP).
    ez = Easer(DEFAULT)
    segs = segments([steady(400, 60)], 0, 1.0, 250.0)
    # (Moving, so the snap is told apart from X3 and X4, which would also stop it: a cut of the slope.)
    for nst, want in ((State(250.0 + 1e-12, -3.0, 0.0), 250.0), (State(-1e-12, 2.0, 0.0), 0.0)):
        out, exc = ez._after(State(nst.y), nst, 4, segs, 250.0, 250.0, "", True)
        if out.y != want or out.v != nst.v or exc:
            rep.fail(f"constants: step 8 on {nst} gives {out} {exc!r}, expected {want} W snapped with its slope, no cut")
    # same_key: equal values first, so a cap of +inf (none) is the same input every tick; under no cap a held line is
    # landed on with one trajectory, not re-planned each tick from the sampled state.
    if not same_key(math.inf, math.inf):
        rep.fail("constants: same_key(inf, inf) is False (every tick under no cap a new input)")
    tr = run([steady(100, 5), steady(300, 30)], [Event(2, "cap", math.inf)], t=DEFAULT)
    if tr.recalcs > 4:
        rep.fail(f"constants: {tr.recalcs} trajectories for one step under no cap (expected at most 4)")
    v = 5.0
    peak = profile_extrema(0.0, v, 0.0, slope_change(v, 0.0, 0.0, DEFAULT))[1]
    if ez._brake_ok(State(250.0 + 1e-7 - peak, v, 0.0), 1, segs, 250.0):
        rep.fail("constants: a stop 1e-7 W past M is accepted (safe braking's tolerance at M is ROUND_SNAP)")
    # Safe braking's slack: a stop may pass the line by up to ε/2, not more (strictly inside X2's ε).
    ez = Easer(DEFAULT)
    segs = segments([steady(100, 60)], 0, 1.0, 2000.0)
    for over, want in ((0.25 * EPS, True), (0.75 * EPS, False)):
        v = 5.0
        peak = profile_extrema(0.0, v, 0.0, slope_change(v, 0.0, 0.0, DEFAULT))[1]
        got = ez._brake_ok(State(100 + over - peak, v, 0.0), 1, segs, 2000.0)
        if got != want:
            rep.fail(f"constants: a stop {over:.2f} W past the line is {'refused' if want else 'accepted'} (slack ε/2)")
    if report:
        print("Constants SLOPE_TOL and VALUE_TOL pinned at their boundaries; the snap, the raw join, the merge"
              f" after the clamp; the landing on 20 000 random inputs (worst end {worst:.2g} W), the meet on 3 000"
              f" (worst end {worst_meet:.2g} W off the line)")


def line_independence(rep: Report, report: bool, n: int = 2000):
    """Round-7 falsifier, blocker 1: for every plan and every tick k, the line segments() returns is
    the same line whichever tick asks (the pieces that end after k, exactly). And it is canonical:
    no two adjacent pieces that are joined, contiguous and collinear."""
    rng = random.Random(5102)
    bad = 0
    for i in range(n):
        t = rng.choice(GRID)
        blocks, _ = random_plan_v7(rng, t)
        blocks = [b for b in blocks if b.ticks > 0]
        mult = rng.choice([1.0, 1.0, 0.95, 1.1])
        m = rng.choice([1e9, rng.uniform(150, 700)])
        full = segments(blocks, 0, mult, m)
        total = sum(b.ticks for b in blocks)
        for k in range(0, total, max(1, total // 60)):
            got = segments(blocks, k, mult, m)
            want = [p for p in full if p.k0 + p.n > k]
            if got != want:
                bad += 1
                if bad <= 3:
                    rep.fail(f"line independence: plan {i} {t}: the line at tick {k} differs from the line at tick 0's tail")
                break
        for p, q in zip(full, full[1:]):
            if q.joined and q.k0 == p.k0 + p.n and collinear(p.s, q.s) and abs(p.at(q.k0) - q.r0) <= VALUE_TOL:
                rep.fail(f"line independence: plan {i} {t}: two adjacent collinear joined pieces at tick {q.k0} (not merged)")
                break
    if report:
        print(f"Line independence: {n} random plans, the line identical whichever tick asks, and canonical")


def recovery(rep: Report, report: bool):
    """D5 after X5 (round 13; round 19: X5 is the input layer's hold): every grid tuning, steps both ways, an offset not
    a number for 4 or 12 ticks from the step's tick or 6 or 12 ticks into the landing; normal planning resumes when it
    is valid again and lands within landing_bound from the recovery tick's state (check_recovery)."""
    before = rep.recoveries
    n = 0
    for t in GRID:
        for d in (2.0, 20.0, t.rise * t.ease, 300.0):
            for a, b in ((300.0, 300.0 + d), (300.0 + d, 300.0)):
                for o in (0, 6, 12):
                    for L in (4, 12):
                        f = 1.01 if b > a else 0.99
                        ev = [Event(20 + o, "offset", f)] + nan_window(20 + o, L, f)
                        tr = run([steady(a, 5), steady(b, 60)], ev, t=t)
                        check(tr, t, rep, f"recovery {a:g}->{b:g} {t} offset not a number {20 + o}..{20 + o + L - 1}", a)
                        n += 1
    if rep.recoveries - before < n // 2:
        rep.fail(f"recovery: only {rep.recoveries - before} of {n} recoveries had their landing checked")
    if report:
        print(f"D5 after X5: {n} runs over {len(GRID)} tunings, {rep.recoveries - before} landings"
              f" checked against landing_bound from the recovery tick")


def persistent_random(rep: Report, report: bool, n: int = 300):
    """X5 from ANY tick and ANY state to the end: random plans (round 7's generator, caps, events), the offset not a
    number from a random onset tick (rounds 13-18: a persistent refusal). Every property, X5's own (check_held)
    included, must hold. Two schemes: this suite's own (seed 7585) and the round-7 falsifier's q4v7 (seeds 31000 + i)."""
    deg = 0
    for scheme in ("own", "q4v7"):
        rng = random.Random(7585)
        for i in range(n):
            if scheme == "q4v7":
                rng = random.Random(31000 + i)
            t = rng.choice(GRID)
            blocks, events = random_plan_v7(rng, t)
            m0 = rng.choice([2000.0, rng.uniform(200, 800)])
            total = sum(b.ticks for b in blocks)
            onset = rng.randrange(max(1, total))
            tr = run(blocks, events + nan_window(onset, None), t=t, m0=m0)
            check(tr, t, rep, f"persistent {scheme}#{i} from tick {onset} {t} {blocks} {events} m0={m0}", tr.y[0])
            deg += sum(tr.held)
    if report:
        print(f"X5 from a random tick to the end: 2 × {n} random plans (incl. the falsifier's q4v7), {deg} held ticks")


def split_equivalence(rep: Report, report: bool, n: int = 300):
    """A ramp split into blocks of one slope (endpoints with float noise) is the single block, tick
    for tick, bitwise: the collinear merge and the key comparison of §7.10.2."""
    rng = random.Random(613)
    worst = 0.0
    for _ in range(n):
        t = rng.choice(GRID)
        s = rng.uniform(-1.5 * t.r_dn, 1.5 * t.r_up)
        w0 = rng.uniform(300, 800)
        d = rng.choice([1, 2, 5, 10, 20])
        nt = int(d / DT)
        pts = [0] + sorted(rng.sample(range(1, nt), min(3, nt - 1))) + [nt]
        split = ([steady(w0, 5)] + [Block(b - a, w0 + s * a * DT + (rng.uniform(-1e-12, 1e-12) if a else 0.0),
                                          w0 + s * b * DT) for a, b in zip(pts, pts[1:])]
                 + [steady(w0 + s * d, 15)])
        for i in range(2, len(split) - 1):    # make each sub-block start where the previous ended
            split[i] = Block(split[i].ticks, split[i - 1].to, split[i].to)
        single = [steady(w0, 5), Block(nt, w0, w0 + s * d), steady(w0 + s * d, 15)]
        a_, b_ = run(split, t=t, m0=4000.0), run(single, t=t, m0=4000.0)
        dev = max(abs(x - y) for x, y in zip(a_.y, b_.y))
        worst = max(worst, dev)
        if dev != 0.0:   # exact at multiplier 1 (the merged slope is recomputed from the endpoints)
            rep.fail(f"split ramp {s:g} W/s {t} {pts}: differs from the single block by {dev:.3g} W")
    if report:
        print(f"Split ramps: {n} plans equal to the single block (largest difference {worst:.3g} W)")


def golden(rep: Report, report: bool, emit: bool = False, pins: bool = True):
    """Golden traces: Σ y over each plan (to 1e-6 W), its off-line ticks and its settle ticks. They pin behaviour
    the properties allow to vary, such as the lead's timing and cap, the chase, the will-rise
    test, the landing's profile from a moving state and the meet. #620's golden vectors carry the same plans tick by
    tick."""
    got = {}
    for name, spec in {**GOLDEN_PLANS, **golden_random()}.items():
        t, blocks, events, origin = spec[:4]
        kw = spec[4] if len(spec) > 4 else {}
        tr = run(blocks, events, t=t, origin=origin, **kw)
        check(tr, t, rep, "golden: " + name, tr.y[0])
        got[name] = (round(sum(tr.y), 6), sum(1 for o in tr.on if not o), sum(1 for x in tr.settle if x))
    if emit:
        print("GOLDEN = {")
        for k, v in got.items():
            print(f"    {k!r}: {v!r},")
        print("}")
        return
    for k, v in got.items():
        if pins and (k not in GOLDEN or abs(GOLDEN[k][0] - v[0]) > 1e-4 or GOLDEN[k][1:] != v[1:]):
            rep.fail(f"golden: {k}: model {v}, pinned {GOLDEN.get(k)}")
    if report:
        print(f"Golden traces: {len(got)} plans " + ("match" if pins else "checked, their sums not compared (--no-golden)"))


def boundary(rep: Report, report: bool, stride: int = 35):
    """Rest-to-rest steps of exactly Δ = rise·ease (and 2·, 3·) up and down, every `stride`-th
    tuning of the full valid set: the input class Ruckig 0.19.4 refused (rounds 5-18). Each lands within P4/P7's
    bound (check_landing)."""
    ts = [Tuning(r, f / 4, e / 4) for r in range(5, 51) for f in range(4, 17) for e in range(4, 17)
          if Tuning(r, f / 4, e / 4).valid()][::stride]
    n = 0
    for t in ts:
        for mul in (1, 2, 3):
            d = t.rise * t.ease * mul
            for a, b in ((300.0, 300.0 - d), (300.0 - d, 300.0)):
                if min(a, b) < 0:
                    continue
                tr = run([steady(a, 5), steady(b, landing_bound(t, b - a, 0.0) + 10)], t=t)
                check(tr, t, rep, f"boundary Δ = {mul}·rise·ease {a:g}->{b:g} {t}", a)
                n += 1
    if report:
        print(f"Δ = rise·ease steps: {n} plans over {len(ts)} tunings")


def pinned(rep: Report, report: bool):
    """Regressions from the safety falsifications of PR #625, exact floats."""
    cases = [
        # Round-5 falsifier, blocker 1: X5 stuck on a plain step (Δ = rise·ease) and its mirror.
        ("stuck step 233 -> 200 W, (11, x2, 3)", Tuning(11, 2.0, 3.0), [steady(233, 10), steady(200, 60)], [], None),
        ("stuck step 200 -> 233 W, (11, x2, 3)", Tuning(11, 2.0, 3.0), [steady(200, 10), steady(233, 60)], [], None),
        ("stuck step 275 -> 200 W, (20, x1.25, 3.75)", Tuning(20, 1.25, 3.75),
         [steady(275, 10), steady(200, 60)], [], None),
        ("stuck mid-plan, (15, x1.5, 2.75)", Tuning(15, 1.5, 2.75),
         [steady(800, 5), ramp(800, 530, 10), ramp(530, 533.75, 5), steady(533.75, 60)], [], None),
        # Round-5 falsifier, blocker 3: near-equal slopes (a split ramp).
        ("split ramp 800 -> 809.7 -> 848.5, defaults", DEFAULT,
         [steady(800, 5), ramp(800, 809.7, 0.5), ramp(809.7, 848.5, 2), steady(848.5, 15)], [], None),
        ("split fall -19.4 W/s (1 s + 0.5 s), (5, x4, 2)", Tuning(5, 4.0, 2.0),
         [steady(800, 5), ramp(800, 780.6, 1), ramp(780.6, 770.9, 0.5), steady(770.9, 15)], [], None),
        # Round-4 falsifier, blocker 1: Ruckig "error in step 1" at the defaults (seed 7, plan 226).
        ("round-4 #269 plan, seed 7 plan 226", DEFAULT,
         [ramp(548.1115998010537, 0, 30), ramp(159.10968483556977, 545.5628042695739, 10),
          steady(65.44805387940211, 5), ramp(65.44805387940211, 0, 5)], [], None),
        # Blocker 2: ramp-to-ramp vertices (rise 50, x2, ease 1; and the defaults).
        ("ramp 37 -> 49.5 W/s, (50, x2, 1)", Tuning(50, 2.0, 1.0),
         [steady(100, 10), ramp(100, 840, 20), ramp(840, 840 + 49.5 * 5, 5), steady(840 + 49.5 * 5, 10)], [], None),
        ("ramp 10 -> 40 W/s, defaults", DEFAULT,
         [ramp(100, 300, 20), ramp(300, 500, 5), steady(500, 10)], [], None),
        ("engagement mid-plan, then a ramp-end vertex, defaults", DEFAULT,
         [steady(150, 5), ramp(150, 100, 10), steady(100, 20)], [Event(30, "engage", 95.0)], None),
        # Nit: X4 in an event-free plan at the defaults.
        ("200 W, 150 W, then 0 W, defaults", DEFAULT,
         [steady(200, 10), steady(150, 5), steady(0, 20)], [], None),
        # Step 6: a fall meets a rising ramp from above (the command must not rise above it).
        ("hold above a rising line, defaults", DEFAULT,
         [steady(300, 10), ramp(200, 400, 20), steady(400, 10)], [], None),
        # Step 5 (hold): an engagement above a fast-rising ramp (seed 585, plan 442).
        ("engagement above a rising ramp, (50, x1.5, 1)", Tuning(50, 1.5, 1.0),
         [ramp(8.7961334282744, 182.11548193531897, 5), steady(182.11548193531897, 10)], [], 61.49644706533412),
        # Safe braking stops at the cap exactly (seed 585, plan 7929).
        ("ramp into the cap, (40, x2, 2)", Tuning(40, 2.0, 2.0),
         [steady(580.7, 5), ramp(580.7, 1131.0, 60)], [], None, 790.99),
        # X3 keeps a falling slope: the cap drops below a command falling at the full rate.
        ("cap drops mid-fall, defaults", DEFAULT,
         [steady(400, 10), steady(100, 30)], [Event(52, "cap", 250.0)], None),
        # Step 7 at 0 W: a falling ramp that ends at 0 W, then a jump up (no lead at a jump).
        ("falling ramp to 0 W, then a jump up, (10, x4, 3)", Tuning(10, 4.0, 3.0),
         [steady(297.26, 1), ramp(297.26, 0, 30), steady(501.46, 30)], [], None),
    ]
    no_cut = {"engagement above a rising ramp, (50, x1.5, 1)", "ramp 37 -> 49.5 W/s, (50, x2, 1)",
              "ramp 10 -> 40 W/s, defaults", "hold above a rising line, defaults", "ramp into the cap, (40, x2, 2)"}
    for case in cases:
        name, t, blocks, events, origin = case[:5]
        m0 = case[5] if len(case) > 5 else 2000.0
        tr = run(blocks, events, t=t, origin=origin, m0=m0)
        check(tr, t, rep, "pinned: " + name, tr.y[0])
        if report:
            print(f"  pinned {name}: tagged {sorted(set(e for e in tr.exc if e))}")
        if name in no_cut and any(e in CUTS for e in tr.exc):
            rep.fail(f"pinned: {name}: a cut {sorted(set(e for e in tr.exc if e in CUTS))} where the design eases")
    # An engagement 2 W off a trajectory at rest, the offset not a number from then on: X5 from the engagement's state
    # (a hold there), never a jump back to the old trajectory.
    tr = run([steady(100, 5), steady(400, 60)], [Event(160, "engage", 402.0)] + nan_window(160, None), t=DEFAULT)
    check(tr, DEFAULT, rep, "pinned: engagement 2 W off a landed trajectory, then the offset not a number", tr.y[0])
    if not all(tr.held[160:]) or abs(tr.y[160] - 402.0) > 1e-9:
        rep.fail("pinned: engagement 2 W off a landed trajectory: not held at the engagement's state")
    # The same while the trajectory is still in flight, at a slow tuning.
    t5 = Tuning(5, 4.0, 4.0)
    ref = run([steady(100, 5), steady(400, 80)], t=t5)
    tr = run([steady(100, 5), steady(400, 80)], [Event(100, "engage", ref.y[99] + 2.0)] + nan_window(100, None), t=t5)
    check(tr, t5, rep, "pinned: engagement 2 W off a rise in flight, then the offset not a number", tr.y[0])
    if not all(tr.held[100:]) or abs(tr.y[100] - ref.y[99] - 2.0) > 1e-9:
        rep.fail("pinned: engagement 2 W off a rise in flight: not held at the engagement's state")
    # A ramp into the cap with X5 from each tick of its approach: the stop never passes M.
    tc = Tuning(40, 2.0, 2.0)
    for k0 in range(36, 52, 3):
        tr = run([steady(580.7, 5), ramp(580.7, 1131.0, 60)], nan_window(k0, None), t=tc, m0=790.99)
        check(tr, tc, rep, f"pinned: ramp into the cap, the offset not a number from tick {k0}", tr.y[0])
    # Random plans the falsifications of PR #625 found, by (seed, plan).
    # (585, 2694), (585, 4693), (7, 2536) need the hold of step 5; (585, 3020), (7, 1773), (7, 5618)
    # need the cap term of step 6 (each fails when that rule is deleted).
    for seed, idx in ((7, 226), (585, 442), (585, 7929), (2, 13093), (2, 19521), (3, 15889),
                      (585, 2694), (585, 4693), (7, 2536), (585, 3020), (7, 1773), (7, 5618)):
        rng = random.Random(seed)
        for i in range(idx + 1):
            t = rng.choice(GRID)
            blocks, events = random_plan(rng, t)
            origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
            m0 = rng.choice([2000.0, rng.uniform(200, 800)])
        tr = run(blocks, events, t=t, origin=origin, m0=m0)
        check(tr, t, rep, f"pinned: seed {seed} plan {idx}", tr.y[0])
    # Round 6's generator: (585, 4670) is Ruckig's slower-answer class (v + a²/(2j) on the limit):
    # with the nominal answer kept it lands 23 s late.
    # (1, 2866, v7) and (7, 1525, v7), round 10: a cap drop below a falling command (X3 keeps the falling slope).
    for seed, idx, gen in ((585, 4670, random_plan_v6), (585, 4191, random_plan_v7), (1, 2866, random_plan_v7),
                           (7, 1525, random_plan_v7)):
        # (585, 4191, v7): a fall to 0 W that floor braking refused by float noise and held 0.75 W up.
        rng = random.Random(seed)
        for i in range(idx + 1):
            t = rng.choice(GRID)
            blocks, events = gen(rng, t)
            origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
            m0 = rng.choice([2000.0, rng.uniform(200, 800)])
        tr = run(blocks, events, t=t, origin=origin, m0=m0)
        check(tr, t, rep, f"pinned: generator {gen.__name__} seed {seed} plan {idx}", tr.y[0])
        if report:
            cuts = sorted(set(e for e in tr.exc if e))
            print(f"  pinned seed {seed} plan {idx}: tagged {cuts}, max |dv| "
                  f"{max(abs(tr.v[k] - tr.v[k - 1]) for k in range(1, len(tr.v))):.2f} W/s")


# The safety falsifiers' repros of PR #625 (f625b: round 5, f625c: round 6, f625d: round 7) and
# track 2's segfault plan, run as plain plans and held to every property (their refusals as X5 windows, round 19).
REPROS = [
    # f625b (round 5's falsifier)
    ("p10 step 233->200", Tuning(11, 2.0, 3.0), [steady(233, 10), steady(200, 600)], {}),
    ("p10 step 200->233", Tuning(11, 2.0, 3.0), [steady(200, 10), steady(233, 600)], {}),
    ("p10 step 275->200", Tuning(20, 1.25, 3.75), [steady(275, 10), steady(200, 600)], {}),
    ("p10 step 233->200 (12)", Tuning(12, 2.0, 2.75), [steady(233, 10), steady(200, 600)], {}),
    ("p2 split -19.4", Tuning(5, 4.0, 2.0), [steady(800, 5), ramp(800, 780.6, 1), ramp(780.6, 770.9, 0.5), steady(770.9, 15)], {"m0": 4000.0}),
    ("p4 -27 then +0.75", Tuning(15, 1.5, 2.75), [steady(800, 5), ramp(800, 530, 10), ramp(530, 533.75, 5), steady(533.75, 300)], {"m0": 4000.0}),
    ("p8 200->158.75", Tuning(15, 2.0, 2.75), [steady(200, 10), steady(158.75, 120)], {}),
    ("p8 158.75->200", Tuning(15, 2.0, 2.75), [steady(158.75, 10), steady(200, 120)], {}),
    ("p8 300->217.5", Tuning(30, 1.0, 2.75), [steady(300, 10), steady(217.5, 120)], {}),
    ("p8 217.5->300", Tuning(30, 1.0, 2.75), [steady(217.5, 10), steady(300, 120)], {}),
    ("bare #269 input 41.25->0", Tuning(15, 1.5, 2.75), [steady(41.25, 5), steady(0, 30)], {}),
    ("probe1 B1", DEFAULT, [ramp(548.1115998010537, 0, 30), ramp(159.10968483556977, 545.5628042695739, 10), steady(65.44805387940211, 5), ramp(65.44805387940211, 0, 5)], {}),
    ("probe1 B2a", Tuning(50, 2.0, 1.0), [steady(100, 10), ramp(100, 840, 20), ramp(840, 840 + 49.5 * 5, 5), steady(840 + 49.5 * 5, 10)], {}),
    ("probe1 B2b", DEFAULT, [steady(100, 10), ramp(100, 300, 20), ramp(300, 500, 5), steady(500, 10)], {}),
    ("probe1 B2b'", DEFAULT, [ramp(100, 300, 20), ramp(300, 500, 5), steady(500, 10)], {}),
    ("probe1 B2c engage", DEFAULT, [steady(150, 5), ramp(150, 100, 10), steady(100, 20)], {"events": [Event(30, "engage", 95.0)]}),
    # f625c (round 6's falsifier)
    ("q1 fall ramp, offset not a number from 58", DEFAULT, [steady(400, 5), ramp(400, 300, 10), steady(300, 30)], {"events": nan_window(58, None)}),
    ("q1 steep fall, offset not a number from 40", DEFAULT, [steady(400, 5), ramp(400, 100, 5), steady(100, 30)], {"events": nan_window(40, None)}),
    ("q2 fall, offset not a number from 58, (5, x4, 4)", Tuning(5, 4.0, 4.0), [steady(400, 5), ramp(400, 300, 10), steady(300, 120)], {"events": nan_window(58, None)}),
    ("q3 jump up to 500, offset not a number from 60", DEFAULT, [steady(400, 5), ramp(400, 300, 10), steady(500, 120)], {"events": nan_window(60, None)}),
    ("q3 jump up to 500, offset not a number from 59", DEFAULT, [steady(400, 5), ramp(400, 300, 10), steady(500, 120)], {"events": nan_window(59, None)}),
    ("q3 300 held, offset not a number from 58", DEFAULT, [steady(400, 5), ramp(400, 300, 10), steady(300, 120)], {"events": nan_window(58, None)}),
    ("q6 800->809.7->848.5", DEFAULT, [steady(800, 5), ramp(800, 809.7, 0.5), ramp(809.7, 848.5, 2), steady(848.5, 15)], {}),
    ("q7 cap 250: 300, ramp to 150 in 0.25 s", DEFAULT, [steady(300, 10), ramp(300, 150, 0.25), steady(150, 60)], {"m0": 250.0}),
    ("q7 cap 250: 300, ramp to 240 in 1 s", DEFAULT, [steady(300, 10), ramp(300, 240, 1), steady(240, 60)], {"m0": 250.0}),
    ("q7 0 W, ramp to 400 in 0.25 s", DEFAULT, [steady(0, 10), ramp(0, 400, 0.25), steady(400, 60)], {}),
    ("q8 cap 250: 400 4 s, ramp to 150", DEFAULT, [steady(100, 10), steady(400, 4), ramp(400, 150, 0.25), steady(150, 30)], {"m0": 250.0}),
    ("q8 cap 250: 300 4 s, ramp to 150", DEFAULT, [steady(100, 10), steady(300, 4), ramp(300, 150, 0.25), steady(150, 30)], {"m0": 250.0}),
    ("q9 cap 250: 400 2 s, ramp to 0", DEFAULT, [steady(100, 10), steady(400, 2), ramp(400, 0, 0.25), steady(0, 30)], {"m0": 250.0}),
    # Ruckig 0.19.4 segfaulted on a target velocity exactly at max_velocity from this plan's state at tick 241 (rounds 8-18)
    ("segfault: a ramp beyond the rate, target velocity at the rate (seed 585, plan 19613)", Tuning(30, 4.0, 4.0),
     [steady(391.25, 2), ramp(391.25, 686.9500551790104, 2), steady(494.0, 15), steady(0.0, 1), ramp(0.0, 106.09132761117559, 5),
      steady(106.09132761117559, 5), steady(554.0, 30), steady(614.0, 0.5), ramp(614.0, 776.9755103030757, 0.5)], {}),
    # f625d (round 7's falsifier)
    ("p3 cap 250, 400 then 300", DEFAULT, [steady(100, 10), steady(400, 6), steady(300, 30)], {"m0": 250.0}),
    ("p3 cap 250, 400 then 300, offset not a number from 40", DEFAULT, [steady(100, 10), steady(400, 6), steady(300, 30)], {"m0": 250.0, "events": nan_window(40, None)}),
    ("p4 cap 250 staircase", DEFAULT, [steady(100, 10)] + [steady(400 - 10 * i, 2) for i in range(10)] + [steady(300, 30)], {"m0": 250.0}),
    ("p4 cap 250 staircase, offset not a number from 40", DEFAULT, [steady(100, 10)] + [steady(400 - 10 * i, 2) for i in range(10)] + [steady(300, 30)], {"m0": 250.0, "events": nan_window(40, None)}),
    ("p5 300, 0, 200", DEFAULT, [steady(300, 10), steady(0, 4), steady(200, 40)], {}),
    ("p5 300, 0, 200, offset not a number from 41", DEFAULT, [steady(300, 10), steady(0, 4), steady(200, 40)], {"events": nan_window(41, None)}),
    ("p5 300, 0, 250, offset not a number from 41", DEFAULT, [steady(300, 10), steady(0, 4), steady(250, 40)], {"events": nan_window(41, None)}),
    ("p6 a near-flat block 8000 s, then a ramp", DEFAULT, [steady(100, 10), Block(32000, 200.0, 200.0 + 1e-9 * 8000 * 0.999), ramp(200.0 + 1e-9 * 8000 * 0.999, 260.0, 30), steady(260, 30)], {}),
]


def run_plan(t: Tuning, bl, kw) -> Trace:
    kw = dict(kw)
    ev = kw.pop("events", [])
    return run(bl, ev, t=t, **kw)


def repros(rep: Report, report: bool) -> None:
    for name, t, bl, kw in REPROS:
        tr = run_plan(t, bl, kw)
        check(tr, t, rep, f"repro: {name}", tr.y[0])
    # The findings of rounds 18-18 fix 2 (FINDINGS, also golden plans): every property and never held; a plan with no
    # event makes no cut at all (any would be outside its domain).
    for name, (t, bl, ev, origin, kw) in FINDINGS.items():
        tr = run(bl, ev, t=t, origin=origin, **kw)
        check(tr, t, rep, f"repro: {name}", tr.y[0])
        if (any(e in CUTS for e in tr.exc) and not ev) or any(tr.held):
            rep.fail(f"repro: {name}: cuts {[(k, e) for k, e in enumerate(tr.exc) if e in CUTS]}, held {sum(tr.held)} ticks")
    # The segfault input itself (fix round 2's pin): the meet below a rising line at (50, x4, 2.75) from a state at
    # 50 W/s, frame slope -33.33 W/s (Ruckig 0.19.4 segfaulted on it). In closed form it is the meet: finite, at rest on
    # the line at its end.
    pr = meet_profile(-160.41668156786292, 50.0, 0.0, -33.333333333333336, _T2.r_up, _T2.r_dn, _T2)
    if pr is None:
        pr = Profile(0.0, 0.0, 0.0, [])
    p_end, v_end, _ = pr.at_time(pr.duration)
    if not (math.isfinite(pr.duration) and abs(v_end + -33.333333333333336) < 1e-6 and abs(p_end) < 1e-6) and pr.segs:
        rep.fail(f"repro: the segfault input: the meet ends {p_end:.3g} W off the line, slope {v_end:.3g}")
    # X5's mechanism: an offset not a number on one tick (tick 25, while the step's trajectory is in force) holds the
    # command on exactly that tick (the stop), and the status is raised on exactly that tick; normal planning resumes
    # on the next.
    plan = [steady(100, 5), steady(300, 30)]
    once = run(plan, [Event(25, "offset", 1.1)] + nan_window(25, 1, 1.1), t=DEFAULT)
    check(once, DEFAULT, rep, "repro: an offset not a number on tick 25", 100.0)
    if [k for k, h in enumerate(once.held) if h] != [25] or once.exc[25] != "X5" or once.invalid != once.held:
        rep.fail(f"repro: an offset not a number on tick 25: held on {[k for k, h in enumerate(once.held) if h]},"
                 f" {once.exc[24:28]}")
    # Inputs not a number four times in 60 s (NaN offsets on ticks 20, 40, 60, 80, each cleared by a valid one on the
    # next tick): the status on exactly those ticks (round 18's recurrence rule is gone with the refusals it counted).
    ev_nan = [e for k_ in (20, 40, 60, 80) for e in nan_window(k_, 1)]
    nn = run([steady(200, 80)], ev_nan, t=DEFAULT)
    check(nn, DEFAULT, rep, "repro: NaN offsets four times in 60 s", 200.0)
    if [k_ for k_, f in enumerate(nn.invalid) if f] != [20, 40, 60, 80]:
        rep.fail(f"repro: NaN offsets four times in 60 s: status on {[k_ for k_, f in enumerate(nn.invalid) if f][:8]}")
    # Recovery on the first valid tick (round 13, mutant "the stop passed through safe braking"): injected#7's skip at
    # tick 51 drops the line 700 W below a command rising at 30 W/s; that tick's offset is not a number (X5's stop).
    # On tick 52 the command falls towards the line.
    rng = random.Random(1585)
    for _ in range(8):
        t7 = rng.choice(GRID)
        b7, e7 = random_plan(rng, t7)
        m7 = rng.choice([2000.0, rng.uniform(200, 800)])
    i7 = run(b7, e7 + nan_window(51, 1), t=t7, m0=m7)
    check(i7, t7, rep, "repro: injected#7, recovery after the skip at tick 51", i7.y[0])
    if not (i7.held[51] and not i7.held[52] and i7.y[52] < i7.y[51] - 0.1):
        rep.fail(f"repro: injected#7: held {i7.held[50:54]}, y {[round(y, 3) for y in i7.y[50:54]]}"
                 " (held on tick 51, normal planning and a fall on tick 52)")
    # D5 on ramps (round 13b's sweep): the recovery from rest below a line falling at 18.7 and 19.5 W/s, near r↓ (the
    # line comes down to the command, then passes it while the command speeds up: the overshoot closed at r↓ + s), and
    # inject445000#1027's plan (an offset onto a 16.5 W/s ramp, plain).
    for name, t5, bl5, ev5 in (
            ("inject445000#1027", Tuning(20, 1.25, 2.75),
             [(60, 496.0, 743.8801236256785), (4, 0.0, 0.0), (4, 0.0, 318.46134944356146),
              (60, 318.46134944356146, 318.46134944356146), (20, 279.3309848721474, 279.3309848721474),
              (40, 251.83098487214738, 251.83098487214738), (2, 279.3309848721474, 279.3309848721474)],
             [Event(85, "offset", 1.05)]),
            ("xs990000#1063", Tuning(20, 1.0, 2.0),
             [(25, 332.7558786085489, 588.7235334699823), (2, 588.7235334699823, 588.7235334699823),
              (126, 588.7235334699823, 0.0), (60, 0.0, 0.0)], nan_window(27, 16)),
            ("xs990000#2110", Tuning(5, 4.0, 2.75),
             [(19, 629.943498540935, 629.943498540935), (180, 875.4017817808011, 0.0), (60, 0.0, 0.0)],
             nan_window(16, 25))):
        r5 = Report()
        tr = run([Block(*b) for b in bl5], ev5, t=t5)
        check(tr, t5, r5, f"repro: D5 on a ramp, {name}", tr.y[0])
        for f in r5.fails:
            rep.fail(f)
        # (#2110: r↓ + s = 0.55 W/s, so its bound outlasts the ramp; checked for every other property.)
        if r5.recoveries == 0 and name == "xs990000#1063":
            rep.fail(f"repro: D5 on a ramp, {name}: no recovery checked")
    # X5 under a cap: the closed-form stop from a rise towards the cap ends at or below M, no cut.
    cap = run([steady(100, 5), steady(400, 40)], [Event(28, "offset", 1.05)] + nan_window(28, None), t=DEFAULT, m0=250.0)
    check(cap, DEFAULT, rep, "repro: X5 mid-rise under a cap of 250 W", 100.0)
    if any(e in CUTS for e in cap.exc) or not cap.held[28]:
        rep.fail(f"repro: X5 under a cap of 250 W: cuts {[e for e in cap.exc if e in CUTS]}")
    # X5 windows on a planned 100 -> 400 -> 100 W at the defaults: no cut, never above the plan.
    for k0, n in ((40, 12), (40, 4), (44, 8)):
        tr = run([steady(100, 10), steady(400, 3), steady(100, 30)], nan_window(k0, n), t=DEFAULT)
        check(tr, DEFAULT, rep, f"repro: 100/400/100 W, offset not a number {k0}..{k0 + n - 1}", 100.0)
        up = max([0.0] + [tr.y[k] - tr.r[k] for k in range(1, len(tr.y)) if tr.y[k] > tr.y[k - 1] + 1e-7])
        if any(e in CUTS for e in tr.exc) or up > EPS:
            rep.fail(f"repro: 100/400/100 W, X5 {k0}..{k0 + n - 1}: cuts {[e for e in tr.exc if e in CUTS]},"
                     f" rose {up:.2f} W above the plan")
    for hi in (300, 400):
        tr = run([steady(100, 10), steady(hi, 4), ramp(hi, 150, 0.25), steady(150, 30)], nan_window(40, None), t=DEFAULT,
                 m0=250.0)
        check(tr, DEFAULT, rep, f"repro: round-6 plan at {hi} W, cap 250, X5 from tick 40", 100.0)
    # Round 11's hand-back plan (2100 W, then a -20 W/s ramp), X5 40..61, then D5.
    ho = run([steady(2100, 10), ramp(1800, 0, 90), steady(0, 30)], nan_window(40, 22), t=DEFAULT, m0=4000.0)
    check(ho, DEFAULT, rep, "repro: 2100 W, then a -20 W/s ramp (X5 40..61)", 2100.0)
    # The hard clamp is absolute whatever the trajectory gives (round 11: since the closed-form floor and braking
    # checks, X3 after the step and X4 never act in the suites, so pin them directly).
    for t in (DEFAULT, Tuning(50, 4.0, 1.0)):
        ez = Easer(t)
        # Below 0 W (X4: at rest at 0 W), and just above M within ε of a line held at M (X3, not X2).
        for line_w, st0, nst, want, cut in ((200.0, State(1.0), State(-3.0, -12.0, -5.0), State(0.0, 0.0, 0.0), "X4"),
                                             (400.0, State(249.9), State(250.3, 1.0, 0.0), State(250.0, 0.0, 0.0), "X3")):
            segs = segments([steady(line_w, 20)], 0, 1.0, 250.0)
            out, exc = ez._after(st0, nst, 4, segs, 250.0, min(line_w, 250.0), "", True)
            if (out.y, out.v, out.a) != (want.y, want.v, want.a) or exc != cut:
                rep.fail(f"repro: the hard clamp on {nst} gives {out} {exc!r}, not {want} {cut}")
    # X5 on ramps within the rates, both ways, at the defaults and the corners (an offset mid-ramp not a number): it
    # stops and holds, then lands back on the ramp (D5).
    for t in [DEFAULT] + CORNERS:
        for f in (0.5, -0.5):
            s_ = f * (t.r_up if f > 0 else t.r_dn)
            w = 300.0 + abs(s_) * 70
            for L in (6, 40):
                tr = run([steady(w, 5), ramp(w, w + s_ * 60, 60), steady(w + s_ * 60, 10)],
                         [Event(60, "offset", 1.0001)] + nan_window(60, L, 1.0001), t=t, m0=1e6)
                check(tr, t, rep, f"repro: X5 {L} ticks on a {s_:g} W/s ramp {t}", w)
    # A cap drop below a command falling at the full rate while X5 holds: X3 after the stop, within its bound.
    for t in (DEFAULT, Tuning(20, 4.0, 2.0)):
        plan = [steady(600, 10), steady(100, 40)]
        free = run(plan, t=t)
        kc = next((k for k in range(40, len(free.y)) if free.v[k] <= -0.9 * t.r_dn), None)
        if kc is None:
            rep.fail(f"repro: cap drop during X5 {t}: the fall 600 -> 100 W never reaches 0.9 r↓")
            continue
        tr = run(plan, [Event(kc + 2, "cap", free.y[kc + 1] - 40.0)] + nan_window(kc, None), t=t)
        check(tr, t, rep, f"repro: a cap drop below a held command at the full falling rate {t}", 600.0)
        if not tr.held[kc] or tr.exc[kc + 2] != "X3":
            rep.fail(f"repro: cap drop during X5 {t}: held {tr.held[kc]}, tick {kc + 2} {tr.exc[kc + 2]!r}")
    # Round 12's falsifier plans (at 45be306): X5 windows over the vertex of a planned fall at -39.5 and -30 W/s
    # (defaults), and the random plan 123000+287.
    for slope in (39.5, 30.0):
        plan = [steady(400, 10), ramp(400, 0, 400 / slope), steady(0, 20)]
        for k0 in range(25, 41, 3):
            for n in (3, 12):
                tr = run(plan, nan_window(k0, n), t=DEFAULT)
                check(tr, DEFAULT, rep, f"repro: planned fall at -{slope:g} W/s, X5 {k0}..{k0 + n - 1}", 400.0)
    rng = random.Random(123000 + 287)
    t = rng.choice(GRID)
    blocks, events = random_plan_v7(rng, t)
    m0 = rng.choice([2000.0, rng.uniform(200, 800), rng.uniform(100, 300)])
    tr = run(blocks, events + nan_window(38, 12), t=t, m0=m0)
    check(tr, t, rep, "repro: random 123000+287 with X5 38..49", tr.y[0])
    # A fall to 0 W, X5 120..127 at its end ((10, x2, 1)).
    t = Tuning(10, 2.0, 1.0)
    tr = run([steady(400, 10), ramp(400, 0, 20), steady(0, 30)], nan_window(120, 8), t=t)
    check(tr, t, rep, "repro: fall to 0 W, X5 120..127 (10, x2, 1)", 400.0)
    # The falsifier's scheme with caps of 100-300 W (seeds 56000 + i), X5 windows: 792 and 1227 (the chain onto the
    # cap, round 12) and 656 (the chain's worst jerk, 1..80).
    for i, win in ((792, None), (1227, None), (656, (1, 80))):
        rng = random.Random(56000 + i)
        t = rng.choice(GRID)
        blocks, events = random_plan_v7(rng, t)
        m0 = rng.choice([2000.0, rng.uniform(200, 800), rng.uniform(100, 300)])
        k0 = rng.randrange(max(1, sum(b.ticks for b in blocks)))
        L = rng.choice([1, 2, 3, 4, 5, 6, 8, 12, 20, 40, 80])
        if win:
            k0, L, m0 = win[0], win[1], 2000.0
        tr = run(blocks, events + nan_window(k0, L), t=t, m0=m0)
        check(tr, t, rep, f"repro: 56000+{i}, X5 {k0}..{k0 + L - 1}", tr.y[0])
    # Landings on M and 0 W, 1 ulp outside them (random plans of seeds 1, 2 and 7, round 12): snapped, not cut.
    for seed, want in ((1, 3167), (2, 6492), (7, 3875), (7, 5964)):
        rng = random.Random(seed)
        for i in range(want + 1):
            t = rng.choice(GRID)
            blocks, events = random_plan_v7(rng, t)
            origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
            m0 = rng.choice([2000.0, rng.uniform(200, 800)])
        tr = run(blocks, events, t=t, origin=origin, m0=m0)
        check(tr, t, rep, f"repro: a landing 1 ulp outside [0, M], seed {seed} plan {want}", tr.y[0])
    # Round 13's falsifier (f625g, at ec2140b): a cap event during X5 (777000 + i; i = 2717 reached 41·j_max at the
    # chain's [0, M] clamp), and the lead from far below the line (125-193 W below the plan).
    for i in (2717,) + tuple(range(0, 120)):
        t, bl, ev, lo = cap_event_plan(i)
        tr = run(bl, ev, t=t)
        check(tr, t, rep, f"repro: cap event during X5 777000+{i}", lo)
    for t in (Tuning(50, 3.0, 3.0), DEFAULT):
        bl = [steady(280, 5), steady(573, 1.25), ramp(573, 0, 10), steady(0, 5)]
        for k0, L in ((16, 80), (16, 20), (20, 12), (22, 8), (16, 8)):
            tr = run(bl, nan_window(k0, L), t=t)
            check(tr, t, rep, f"repro: 280/573 W then a fall to 0 W, X5 {k0}..{k0 + L - 1} {t}", 280.0)
    # The check itself: a cut is tested against its domain on every tick, also inside the band (a cut at rest).
    tr = run([steady(200, 20)], t=DEFAULT)
    tr.exc[40] = "X2"
    self_rep = Report()
    check(tr, DEFAULT, self_rep, "self-test", 200.0)
    if not any("outside its domain" in f for f in self_rep.fails):
        rep.fail("repro: check() does not test a cut's domain inside the band")
    # ... X5 against the closed-form stop: a held tick moved 1e-3 W off it fails.
    tr = run([steady(100, 5), steady(300, 30)], [Event(25, "offset", 1.1)] + nan_window(25, None), t=DEFAULT)
    tr.y[30] += 1e-3
    self_rep = Report()
    check_held(tr, DEFAULT, self_rep, "self-test")
    if not any("off the closed-form stop" in f for f in self_rep.fails):
        rep.fail("repro: check_held() does not test X5's path")
    # ... and P8: a held tick whose input was valid fails check_status.
    tr = run([steady(100, 5), steady(300, 30)], t=DEFAULT)
    tr.held[30] = True
    self_rep = Report()
    check_status(tr, self_rep, "self-test")
    if not any("P8" in f for f in self_rep.fails):
        rep.fail("repro: check_status() does not fail a hold with every input valid")
    if report:
        print(f"Repros: {len(REPROS)} falsifier plans (f625b/c/d) and the segfault plan, {len(FINDINGS)} findings of"
              " rounds 18-19's falsifiers (never held, no cut without an event); X5's mechanism pinned; the plans of"
              " rounds 11-13's falsifiers with X5 windows")


def cap_event_plan(i: int):
    """Round 13's falsifier (f625g) scheme, seed 777000 + i: a step up, a cap event at a random tick
    near it (from 20 W below the low level to the high one), an X5 window around the event (rounds 13-18: refusals).
    Returns (tuning, blocks, events, start value)."""
    rng = random.Random(777000 + i)
    t = rng.choice(GRID)
    lo = rng.uniform(50, 300)
    hi = lo + rng.uniform(50, 400)
    bl = [steady(lo, 10), steady(hi, 15), steady(hi, 30)]
    ke = rng.randrange(41, 95)
    cap = rng.uniform(lo - 20, hi)
    k0 = rng.randrange(ke - 8, ke + 3)
    L = rng.choice([1, 2, 3, 4, 6, 8, 12, 20, 40])
    return t, bl, [Event(ke, "cap", cap)] + nan_window(k0, L), lo


def invalid_windows(rep: Report, report: bool, n: int = 300):
    """An X5 window of 1-40 ticks (the offset not a number) at a random place in random plans (round 7's generator, the
    falsifiers' schemes: seeds 56000 + i and 70000 + i; rounds 13-18: refusal windows). Every property holds, P1-P7
    outside X5 and X5's own (check_held, check_recovery) inside and after it."""
    held_ticks = 0
    for base_seed in (56000, 70000):
        for i in range(n):
            rng = random.Random(base_seed + i)
            t = rng.choice(GRID)
            blocks, events = random_plan_v7(rng, t)
            m0 = rng.choice([2000.0, rng.uniform(200, 800)])
            total = sum(b.ticks for b in blocks)
            k0 = rng.randrange(max(1, total))
            L = rng.choice([1, 2, 3, 4, 6, 8, 12] if base_seed == 56000 else [4, 5, 6, 8, 12, 20, 40])
            b = run(blocks, events + nan_window(k0, L), t=t, m0=m0)
            check(b, t, rep, f"X5 window {base_seed}+{i} ticks {k0}..{k0 + L - 1} {t}", b.y[0])
            held_ticks += sum(b.held)
    if report:
        print(f"X5 windows: 2 × {n} random plans, {held_ticks} held ticks")


def fall_plan(i: int):
    """invalid_falls' plan i (seed 121000 + i): (tuning, blocks, cap, the X5 window's first tick, its ticks)."""
    rng = random.Random(121000 + i)
    t = rng.choice(GRID)
    w = rng.uniform(50, 800)
    lo = rng.choice([0.0, rng.uniform(0, w)])
    s = rng.uniform(0.2, 1.0) * t.r_dn
    pre = rng.choice([steady(w, 10), ramp(w * 0.6, w, rng.uniform(5, 15))])
    blocks = [pre, ramp(w, lo, (w - lo) / s), steady(lo, 20)]
    v = pre.ticks
    k0 = rng.randrange(max(1, v - 30), v + blocks[1].ticks + 8)
    L = rng.choice([1, 2, 3, 4, 6, 8, 12, 20, 40])
    m0 = rng.choice([2000.0, rng.uniform(lo + 1, w * 1.2)])
    return t, blocks, m0, k0, L


def golden_random() -> dict:
    """Golden plans drawn from the generators (round 12), in GOLDEN_PLANS' format. They pin rules whose change
    moves a trace without breaking a property: the lead's timing from a moving state, and X5 and the landing
    after it on planned falls (rounds 13-18: refusal windows; round 19: the offset not a number)."""
    out = {}
    for i in (29, 202, 358):
        t, blocks, m0, k0, L = fall_plan(i)
        out[f"planned fall #{i}, offset not a number {k0}..{k0 + L - 1}"] = (t, blocks, nan_window(k0, L), None,
                                                                                dict(m0=m0))
    rng = random.Random(56000 + 87)
    t = rng.choice(GRID)
    blocks, events = random_plan_v7(rng, t)
    m0 = rng.choice([2000.0, rng.uniform(200, 800), rng.uniform(100, 300)])
    out["random 56000+87 (the lead from a moving state)"] = (t, blocks, events, None, dict(m0=m0))
    return out


def invalid_falls(rep: Report, report: bool, n: int = 400):
    """X5 windows of 1-40 ticks on planned falls (a held or rising line, then a ramp down at 20-100 % of r↓, possibly
    under a cap), placed from 30 ticks before the fall's vertex to its end: every property holds (round 12's suite, its
    refusals as the offset not a number)."""
    for i in range(n):
        t, blocks, m0, k0, L = fall_plan(i)
        b = run(blocks, nan_window(k0, L), t=t, m0=m0)
        check(b, t, rep, f"X5 on a planned fall #{i} {t}, cap {m0:.1f}, ticks {k0}..{k0 + L - 1}", b.y[0])
    if report:
        print(f"X5 windows on planned falls: {n} plans")


def cap_events(rep: Report, report: bool, n: int = 400):
    """Round 13's falsifier scheme: a cap event during an X5 window (cap_event_plan). Every property holds; the cap's
    position step is X3's (in its domain and bound), X5's stop otherwise."""
    for i in range(n):
        t, bl, ev, lo = cap_event_plan(i)
        tr = run(bl, ev, t=t)
        check(tr, t, rep, f"cap event during X5 777000+{i}", lo)
    # The easer's side of the input layer's contract (round 10): run() never gives it a cap that is not a number >= 0,
    # so this is driven directly. Given one (NaN, -inf, -1 W) after a valid 300 W cap, the easer must not raise: it
    # keeps the last valid cap, raises the fault and holds (X5).
    for bad in (math.nan, -math.inf, -1.0):
        ez = Easer(DEFAULT)
        st = State(200.0, 0.0, 0.0)
        try:
            for k in range(1, 40):
                seg_k = segments([Block(400, 200.0, 400.0)], k, 1.0)
                st, _ = ez.step(st, k, seg_k, 300.0 if k < 20 else bad, False)
                if k >= 20 and not (ez.plan_invalid and st.y <= 300.0 + EPS and math.isfinite(st.y)):
                    rep.fail(f"the easer given a cap of {bad!r} W at k={k}: command {st.y!r} W, fault "
                             f"{ez.plan_invalid}: not the last valid cap (300 W) held with the fault raised")
                    break
        except Exception as exc:   # noqa: BLE001 - a raise is the failure
            rep.fail(f"the easer given a cap of {bad!r} W raised {type(exc).__name__}: {exc}")
    if report:
        print(f"Cap events during X5: {n} plans; the easer given an invalid cap: 3 cases")


def invalid_plan(rng, t, total: int, m0: float) -> list[Event]:
    """The invalid-input generator's events (round 19): 1-4 inputs not a number on random ticks: an offset (NaN or ±inf)
    for 1-80 ticks or to the end, a cap (NaN or -inf) until a valid one (a random cap, or none: +inf), or an
    engagement (NaN or ±inf, at rest at the last command sent)."""
    ev = []
    for _ in range(1 + rng.randrange(4)):
        k0 = rng.randrange(max(1, total))
        kind = rng.choice(["offset", "offset", "cap", "engage"])
        bad = rng.choice([math.nan, math.inf, -math.inf])
        L = rng.choice([1, 2, 4, 8, 20, 80, None])
        if kind == "offset":
            ev += [Event(k0, "offset", bad)] + ([] if L is None else [Event(k0 + L, "offset", rng.choice([1.0, 0.95, 1.05]))])
        elif kind == "cap":
            ev += [Event(k0, "cap", rng.choice([math.nan, -math.inf]))] + (
                [] if L is None else [Event(k0 + L, "cap", rng.choice([m0, math.inf, rng.uniform(150, 700)]))])
        else:
            ev.append(Event(k0, "engage", bad))
    return ev


def invalid_random(rep: Report, report: bool, n: int = 2000, seed: int = 19585):
    """Round 19: random plans (round 7's generator, with engagements and caps, as randoms()) with inputs not a number
    (invalid_plan; rounds 13-18 injected refusals here). Every property holds: X5 exactly on the invalid ticks, its
    path the closed-form stop, the output finite and in [0, max(M, 0)], D5 after it, X2-X4 only in their domain."""
    rng = random.Random(seed)
    held_ticks = 0
    for i in range(n):
        t = rng.choice(GRID)
        blocks, events = random_plan_v7(rng, t)
        origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
        m0 = rng.choice([2000.0, rng.uniform(200, 800)])
        total = sum(b.ticks for b in blocks)
        bad = invalid_plan(rng, t, total, m0)
        tr = run(blocks, events + bad, t=t, origin=origin, m0=m0)
        if not tr.y:
            continue
        check(tr, t, rep, f"invalid input {seed}#{i} {t} {blocks} {events + bad} origin {origin} m0={m0}", tr.y[0])
        held_ticks += sum(tr.held)
    if report:
        print(f"Inputs not a number (round 19): {n} random plans, {held_ticks} held ticks (X5), every one an invalid"
              " input's (P8)")


def ramp_pairs(rep: Report, report: bool):
    """Ramp-to-ramp vertices (continuous, every slope pair) at the corners of the bounds and the
    defaults: steady, ramp s1 for 10 s, ramp s2 for 5 s, steady."""
    n = 0
    for t in [DEFAULT] + CORNERS:
        slopes = sorted(set([0.0] + [f * t.r_up for f in (0.1, 0.5, 0.74, 0.99, 1.0, 1.5)] +
                            [-f * t.r_dn for f in (0.1, 0.5, 0.74, 0.99, 1.0, 1.5)]))
        for s1 in slopes:
            for s2 in slopes:
                w0 = 1500.0
                w1 = w0 + s1 * 10
                w2 = w1 + s2 * 5
                if min(w1, w2) < 0:
                    continue
                tr = run([steady(w0, 5), ramp(w0, w1, 10), ramp(w1, w2, 5), steady(w2, 15)], t=t, m0=4000.0)
                check(tr, t, rep, f"ramp pair {s1:g} -> {s2:g} W/s {t}", tr.y[0])
                n += 1
    if report:
        print(f"Ramp-to-ramp vertices: {n} slope pairs over the defaults and {len(CORNERS)} bound corners")


def held(rep: Report, report: bool, n: int = 3000):
    """P4 and P7 onto a held line from rest: a rise lands within Δ/r↑ + τ (+ 0.75 s), a fall is at
    or below the line within Δ/r↓ + τ(1 + f)/2 (+ 0.75 s), the time to reach r↓ at the same
    acceleration and jerk limits."""
    rng = random.Random(634)
    worst_up = worst_dn = -1e9
    for _ in range(n):
        t = rng.choice(GRID)
        up = rng.random() < 0.5
        delta = rng.uniform(1, 600)
        a = rng.uniform(0, 600) if up else rng.uniform(delta, 1200)
        b = a + delta if up else a - delta
        r = t.r_up if up else t.r_dn
        ease_t = t.ease if up else t.ease * (1 + t.factor) / 2
        bound = delta / r + ease_t
        tr = run([steady(b, bound + 30)], t=t, y0=a)
        check(tr, t, rep, f"held {a:.1f}->{b:.1f} {t}", a)
        if up:
            lt = land_time(tr)
            if lt is None:      # never on the line by the plan's end (fix round 4: a crash, now a failure)
                lt = math.inf
            worst_up = max(worst_up, lt - bound)
            if lt > bound + 0.75:
                rep.fail(f"P4 held {a:.1f}->{b:.1f} {t}: {lt} s > {bound:.2f} + 0.75")
        else:
            above = next(((k + 1) * DT for k in range(len(tr.y)) if tr.y[k] <= tr.r[k] + EPS), math.inf)
            worst_dn = max(worst_dn, above - bound)
            if above > bound + 0.75:
                rep.fail(f"P7 held {a:.1f}->{b:.1f} {t}: {above} s > {bound:.2f} + 0.75")
    if report:
        print(f"Held lines from rest ({n}): rise lands within Δ/r↑ + τ {worst_up:+.2f} s at worst;"
              f" a fall is at or below the line within Δ/r↓ + τ(1+f)/2 {worst_dn:+.2f} s at worst")


def random_plan_v6(rng, t):
    """Round 6's generator: random_plan's mix, plus the inputs round 5's falsifier showed it lacked.
    - Grid-exact steps: Δ = rise·ease and its multiples (Ruckig's #269-class boundary), and levels
      on the 0.25 W grid.
    - Ramps split into blocks of one slope with float noise in the endpoints (slopes ~1e-13 apart)."""
    blocks, w = [], round(rng.uniform(0, 500) * 4) / 4
    for _ in range(rng.randint(2, 8)):
        secs = rng.choice([0.25, 0.5, 1, 2, 5, 10, 15, 30, 60])
        kind = rng.random()
        if kind < 0.45:
            pick = rng.random()
            if pick < 0.4:
                w = max(0.0, w + rng.choice([-1, 1]) * t.rise * t.ease * rng.choice([1, 2, 3, 0.5]))
            elif pick < 0.7:
                w = round(rng.uniform(0, 600) * 4) / 4
            else:
                w = rng.uniform(0, 600)
            blocks.append(steady(w, secs))
        else:
            start = w if rng.random() < 0.6 else rng.uniform(0, 600)
            slope = (rng.uniform(-t.r_dn, t.r_up) if kind < 0.8
                     else rng.choice([-1, 1]) * rng.uniform(t.r_up, 3 * t.r_dn))
            end = max(0.0, start + slope * secs)
            n = int(round(secs / DT))
            if n >= 3 and rng.random() < 0.35:
                cut = sorted(rng.sample(range(1, n), min(2, n - 1)))
                pts = [0] + cut + [n]
                vals = [start + (end - start) * p / n for p in pts]
                vals = [vals[0]] + [v + rng.uniform(-1e-12, 1e-12) for v in vals[1:-1]] + [vals[-1]]
                for (a, b), (va, vb) in zip(zip(pts, pts[1:]), zip(vals, vals[1:])):
                    blocks.append(Block(b - a, va, vb))
            else:
                blocks.append(ramp(start, end, secs))
            w = end
    total = sum(b.ticks for b in blocks)
    events = []
    for _ in range(rng.randint(0, 3)):
        kind = rng.choice(["offset", "cap", "skip", "engage"])
        val = {"offset": rng.choice([0.9, 0.95, 1.05, 1.1]), "cap": rng.uniform(150, 700), "skip": 0.0,
               "engage": rng.uniform(0, 400)}[kind]
        events.append(Event(rng.randrange(max(1, total)), kind, val))
    return blocks, events


def random_plan_v7(rng, t):
    """Round 7's generator: v6's mix, plus the shapes round 6's falsifier found it never drew.
    - Clamp then drop: a block far above any cap, then a fall within one tick to a lower block
      (the clamped line jumps where the unclamped one was continuous).
    - Ramps that start at exactly 0 W."""
    blocks, events = random_plan_v6(rng, t)
    extra = rng.random()
    if extra < 0.25:
        hi, low = rng.uniform(800, 1500), rng.choice([0.0, rng.uniform(0, 400)])
        at = rng.randrange(len(blocks) + 1)
        blocks[at:at] = [steady(hi, rng.choice([1, 2, 4, 8])), ramp(hi, low, rng.choice([0.25, 0.5, 1])),
                         steady(low, rng.choice([5, 15, 30]))]
    elif extra < 0.45:
        at = rng.randrange(len(blocks) + 1)
        top = rng.uniform(50, 500)
        blocks[at:at] = [steady(0.0, rng.choice([1, 5])), ramp(0.0, top, rng.choice([0.25, 1, 5, 20])),
                         steady(top, rng.choice([5, 15]))]
    return blocks, events


def random_plan(rng, t):
    blocks, w = [], rng.uniform(0, 500)
    for _ in range(rng.randint(2, 8)):
        secs = rng.choice([0.25, 0.5, 1, 2, 5, 10, 15, 30, 60])
        kind = rng.random()
        if kind < 0.4:
            w = rng.uniform(0, 600)
            blocks.append(steady(w, secs))
        else:
            start = w if rng.random() < 0.6 else rng.uniform(0, 600)
            slope = (rng.uniform(-t.r_dn, t.r_up) if kind < 0.75
                     else rng.choice([-1, 1]) * rng.uniform(t.r_up, 3 * t.r_dn))
            end = max(0.0, start + slope * secs)
            blocks.append(ramp(start, end, secs))
            w = end
    total = sum(b.ticks for b in blocks)
    events = []
    for _ in range(rng.randint(0, 3)):
        kind = rng.choice(["offset", "cap", "skip", "engage"])
        val = {"offset": rng.choice([0.9, 0.95, 1.05, 1.1]), "cap": rng.uniform(150, 700), "skip": 0.0,
               "engage": rng.uniform(0, 400)}[kind]
        events.append(Event(rng.randrange(max(1, total)), kind, val))
    return blocks, events


def _pin(spec, **kw):
    t, blocks, events, origin, m0 = spec
    return t, blocks, events, origin, dict(m0=m0, **kw)


# The falsifiers of PR #712 (round 18's fix rounds), as plans: the port's own two findings from its generator
# (port_plan), the fault-free plans the falsifiers found, and f712c's (at 4b958c87). Defined here, after the
# generators they are drawn from. Each degraded, was refused, or segfaulted with Ruckig in the loop.
_T2 = Tuning(50, 4.0, 2.75)
_K = 2 * 2 ** -20 * 50      # two of round 13's twin margins (2⁻²⁰) at r↑ = 50 W/s: fix round 1's band
_S_UP = 50 - 1.01 * _K      # a rising slope just inside fix round 1's band edge
_S_DN = -(200 - 1.01 * 2 * 2 ** -20 * 200)
_S_F1 = 50 - 2.05 * _K      # f712c F1: landable (fix round 2) at M = 65 535 W, degraded 4 ticks
FIX = {
    "PR #693 finding 1, the port's plan (50, x3, 1), seed 1996470693720483841": _pin(port_plan(1996470693720483841)),
    "PR #693 finding 2, the port's plan (10, x4, 1.5), seed 4795051404215482607": _pin(port_plan(4795051404215482607)),
    # A slope at the rate plus noise (-119.9999999999988 W/s, r↓ = 120 W/s): Ruckig degraded fault-free (round 18).
    "fix 1: a slope at r↓ plus noise, then a skip (40, x3, 2), seed 105 plan 194": _pin(seeded_plan(105, 194)),
    "fix 1: a slope at r↓ plus noise (40, x2, 1), seed 108 plan 2789": _pin(seeded_plan(108, 2789)),
    # The lead→line handover re-planned on Ruckig's velocity boundary, a slow answer let through: P4 missed.
    "fix 1: the lead's handover on the velocity boundary (8, x3, 3), seed 1001 plan 4468": _pin(seeded_plan(1001, 4468)),
    # Ruckig 0.19.4 segfaulted (exit 139) on a current velocity exactly at max_velocity, in the meet below a rising line.
    "fix 2: the plan that segfaulted Ruckig 0.19.4 (50, x4, 2.75)": (
        _T2, [Block(8, 100, 233.33333333333334), Block(60, 500, 0.0), Block(40, 0.0, 0.0)], [], None, {}),
    # Ruckig and its twin refused the meet onto a near-rate ramp for 54 ticks at 047fe9f (band.py 504 plan 1412).
    "fix 2: a rising ramp 2.6e-4 W/s inside r↑, Ruckig refused 54 ticks at 047fe9f (50, x3, 4), band 504#1412": (
        Tuning(50, 3.0, 4.0), [Block(3, 1265.0195316450024, 1152.519531645003), Block(9, 1152.519531645003, 815.019531645003),
                              Block(3, 815.019531645003, 702.5195316450024), Block(61, 702.5195316450024, 1465.0155490144605),
                              Block(40, 1465.0155490144605, 1465.0155490144605)], [], None, {}),
    "fix 2: a rising ramp 9.6e-5 W/s inside r↑, after a fall (50, x4, 2.75)": (
        _T2, [Block(6, 300.0, 0.0), Block(40, 0.0, _S_UP * 10), Block(40, _S_UP * 10, _S_UP * 10)], [], None, {}),
    "fix 2: a falling ramp 3.9e-4 W/s inside r↓, from an engagement (50, x4, 2.75)": (
        _T2, [Block(1, 447.9, 447.9), Block(7, 447.9, 447.9 + _S_DN * 1.75),
              Block(4, 447.9 + _S_DN * 1.75, 447.9 + _S_DN * 1.75)], [], 127.8, {}),
    # f712c (the falsifier of PR #712 at 4b958c87). F1: a long ramp 2e-4 W/s inside r↑ at M = 65 535 W (degraded 4
    # ticks: landable at that M). F2: 30 min of 20 s blocks alternating 300/150 W (with 8 refused ticks at each change the
    # fault gate never fired; fault-free here). F3: the lead's capped velocity 2.5e-7 W/s off the next slope (degraded 5
    # ticks). F4: ramps 1e-6 W/s apart at the defaults (on-limit states, the twin refused: the status on 80 ticks). F5:
    # a fall into a slope 1.5e-6 W/s away at (5, x4, 4) (17 degraded ticks, the status on 9).
    "f712c F1: a ramp 2e-4 W/s inside r↑ to 65 kW (50, x4, 2.75)": (
        _T2, [Block(6, 300.0, 0.0), Block(5200, 0.0, _S_F1 * 1300), Block(40, _S_F1 * 1300, _S_F1 * 1300)], [], None,
        dict(m0=65535.0)),
    "f712c F2: 30 min of 20 s blocks, 300/150 W": (
        DEFAULT, [steady(300.0 if i % 2 == 0 else 150.0, 20) for i in range(90)], [], None, {}),
    "f712c F3: the lead's capped velocity off the next slope (50, x1, 3)": (
        Tuning(50, 1.0, 3.0), [Block(4, 205.27759033651068, 155.52759008651068),
                               Block(8, 155.52759008651068, 56.027590086510685), Block(8, 56.03, 56.03)], [], None, {}),
    "f712c F4: ramps 1e-6 W/s apart, the defaults": (
        DEFAULT, [Block(8, 200.0, 200.0), Block(40, 200.0, 300.0), Block(40, 300.0, 399.99999),
                  Block(40, 399.99999, 499.99997), Block(40, 499.99997, 599.99994), Block(40, 599.99994, 699.9999),
                  Block(40, 699.9999, 699.9999)], [], None, {}),
    "f712c F5: a fall into a slope 1.5e-6 W/s away (5, x4, 4)": (
        Tuning(5, 4.0, 4.0), [Block(16, 1500.0, 1500.0 - 15 * (1 + 1e-7) * 4),
                              Block(40, 1500.0 - 15 * (1 + 1e-7) * 4, 1500.0 - 15 * (1 + 1e-7) * 4 - 150.0),
                              Block(20, 1500.0 - 15 * (1 + 1e-7) * 4 - 150.0, 1500.0 - 15 * (1 + 1e-7) * 4 - 150.0)],
        [], None, {}),
    # f712d (the falsifier of PR #712 at a2e60d27): short falls. The lead onto a short falling ramp's line could not
    # leave it in time: the command fell far under the level the fall ended at (round 19 at a2e60d27; round 18 for
    # slopes up to 0.95·r↓, chased above). Safe braking below (step 6) fixes them; P9 checks them.
    "f712d: a 1-tick fall at 0.99·r↓ to 540.1 W, the defaults (63.5 W under at a2e60d27)": (
        DEFAULT, [Block(160, 550.0, 550.0), Block(1, 550.0, 540.1), Block(160, 540.1, 540.1)], [], None, {}),
    "f712d: a 2-tick fall at 0.999·r↓ to 530.02 W, the defaults (sf2: 54 W under)": (
        DEFAULT, [Block(160, 550.0, 550.0), Block(2, 550.0, 530.02), Block(160, 530.02, 530.02)], [], None, {}),
    "f712d: a 1-tick fall at 0.5·r↓, the defaults (34 W under in rounds 18 and 19)": (
        DEFAULT, [Block(160, 550.0, 550.0), Block(1, 550.0, 545.0), Block(160, 545.0, 545.0)], [], None, {}),
    "f712d: a 1-tick fall at 0.999·r↓ to 512.54 W (50, x3, 4) (sf6: down to 11.65 W)": (
        Tuning(50, 3.0, 4.0), [Block(160, 550.0, 550.0), Block(1, 550.0, 512.54), Block(160, 512.54, 512.54)], [], None, {}),
    "f712d: a 2-tick fall to 474 W (40, x4, 4) (down to 8.2 W in rounds 18 and 19)": (
        Tuning(40, 4.0, 4.0), [Block(160, 550.0, 550.0), Block(2, 550.0, 474.0), Block(160, 474.0, 474.0)], [], None, {}),
    "f712d: an 8-tick fall to 191.69 W, then 791.69 W (50, x4, 4) (138 W under in rounds 18 and 19)": (
        Tuning(50, 4.0, 4.0), [Block(124, 547.25, 547.25), Block(8, 547.25, 191.69), Block(20, 791.69, 791.69),
                               Block(40, 791.69, 791.69)], [], None, {}),
    "f712d CAP31#3541: the same with a cap of 299.89 W at tick 113 (X3's floor, 18.64 W, rounds 18 and 19)": (
        Tuning(50, 4.0, 4.0), [Block(124, 547.25, 547.25), Block(8, 547.25, 191.69), Block(20, 791.69, 791.69),
                               Block(40, 791.69, 791.69)], [Event(113, "cap", 299.89)], None, {}),
    "fix round 1: the ramp pair 75 -> -37 W/s (50, x1, 4) (a rise braking into a lead, 10 W under)": (
        Tuning(50, 1.0, 4.0), [steady(1500, 5), ramp(1500, 2250, 10), ramp(2250, 2065, 5), steady(2065, 15)], [], None,
        dict(m0=4000.0)),
    # f712e (the falsifier of PR #712 at 9c252603): leads into a fall refused. Fix round 1's floor looked only as far as
    # the probed stop lasts, so a lead's first state, or a command below a falling line, was refused against the line
    # in force and braked to rest, then closed at r↓ − |s| (fix round 2: floor_envelope; P10 checks them).
    "f712e: a ramp 1000 -> 240 W at 0.95·r↓, the defaults (26.08 W above, 16.75 s off at 9c252603)": (
        DEFAULT, [Block(160, 1000.0, 1000.0), Block(80, 1000.0, 240.0), Block(200, 240.0, 240.0)], [], None, {}),
    "f712e: a ramp at -30 W/s (30, x2, 3) (13.2 W above, 5.5 s off at 9c252603)": (
        Tuning(30, 2.0, 3.0), [Block(160, 1000.0, 1000.0), Block(80, 1000.0, 400.0), Block(200, 400.0, 400.0)], [], None,
        {}),
    "f712e: a jump up onto a ramp at 0.99·r↓ (20, x1, 2) (20.75 s off at 9c252603)": (
        Tuning(20, 1.0, 2.0), [Block(40, 400.0, 400.0), Block(80, 420.0, 24.0), Block(80, 24.0, 24.0)], [], None, {}),
    "f712e: a 10-s ramp 550 -> 352 W (20, x1, 2) (10.75 s off at 9c252603)": (
        Tuning(20, 1.0, 2.0), [Block(160, 550.0, 550.0), Block(40, 550.0, 352.0), Block(400, 352.0, 352.0)], [], None,
        {}),
    "f712e b1: a 1-tick fall to 545 W, 2 s held, then a 1-s fall to 450 W, the defaults (11.8 W under the held line)": (
        DEFAULT, [Block(160, 550.0, 550.0), Block(1, 550.0, 545.0), Block(8, 545.0, 545.0), Block(4, 545.0, 450.0),
                  Block(160, 450.0, 450.0)], [], None, {}),
    "fix round 2: a held level 2 s before a jump down to 0 W (40, x4, 4) (284 W under it with the floor past the jump)": (
        Tuning(40, 4.0, 4.0), [Block(160, 550.0, 550.0), Block(1, 550.0, 550.0 - 0.99 * 160.0 * DT),
                               Block(8, 550.0 - 0.99 * 160.0 * DT, 550.0 - 0.99 * 160.0 * DT), Block(80, 0.0, 0.0)],
        [], None, {}),
    "fix round 2: a reversal 25 -> -44.43 W/s (50, x1, 2) (39.5 W above while the brake probe judged its rest)": (
        Tuning(50, 1.0, 2.0), [Block(40, 257.6088818948611, 507.6088818948611),
                               Block(24, 507.6088818948611, 241.03025503592175),
                               Block(40, 241.03025503592175, 241.03025503592175)], [], None, {}),
    # f712f (the falsifier of PR #712 at 9fc7d70e) and fix round 3's own sweeps: a fall after a short held level, a
    # reversal near r↓, a stall mid-fall. Step 6's stop to rest rose above a line about to fall, so the lead was refused
    # and the command lagged at r↓ − |s| (fix round 3: the landing onto the falling line, the floor's landing).
    "f712f B1: a 1-tick step to 998 W, 1 s held, a fall at 0.95·r↓, the defaults (44.85 W above, 22 s at 9fc7d70e)": (
        DEFAULT, [Block(160, 1000.0, 1000.0), Block(1, 1000.0, 998.0), Block(4, 998.0, 998.0), Block(80, 998.0, 238.0),
                  Block(200, 238.0, 238.0)], [], None, {}),
    "f712f B1: a 1-tick step to 1492.5 W, 0.5 s held, a fall at 0.9·r↓ (30, x2, 2.75) (its worst)": (
        Tuning(30, 2.0, 2.75), [Block(40, 1500.0, 1500.0), Block(1, 1500.0, 1492.5), Block(2, 1492.5, 1492.5),
                                Block(80, 1492.5, 412.5), Block(40, 412.5, 0.0), Block(124, 0.0, 0.0)], [], None, {}),
    "f712f B2: a 1-tick step to 980 W, 2 s held, a fall at 0.95·r↓, the defaults (70.09 W above, 24 s, in every model)": (
        DEFAULT, [Block(160, 1000.0, 1000.0), Block(1, 1000.0, 980.0), Block(8, 980.0, 980.0), Block(80, 980.0, 220.0),
                  Block(200, 220.0, 220.0)], [], None, {}),
    "f712f N1: a 1-s rise to 515 W, then a fall to 420 W (50, x1, 2) (the stall mid-fall)": (
        Tuning(50, 1.0, 2.0), [Block(160, 500.0, 500.0), Block(4, 500.0, 515.0), Block(8, 515.0, 420.0),
                               Block(160, 420.0, 420.0)], [], None, {}),
    "fix round 3: a rise at r↑ into a fall at 0.99·r↓ (50, x1, 2) (48.5 W above at 9fc7d70e and round 18)": (
        Tuning(50, 1.0, 2.0), [Block(160, 500.0, 500.0), Block(12, 500.0, 650.0), Block(40, 650.0, 155.0),
                               Block(160, 155.0, 155.0)], [], None, {}),
    "fix round 3: a 1-s rise into a fall at 0.7·r↓, the defaults (14 W above in a prototype probing the landing only while rising)": (
        DEFAULT, [Block(160, 500.0, 500.0), Block(4, 500.0, 518.0), Block(40, 518.0, 238.0), Block(160, 238.0, 238.0)],
        [], None, {}),
    "fix round 3: a 3-s rise at 0.3·r↑ into a fall at 0.3·r↓ (30, x2, 2.75) (4.6 W above: the stop's peak unled)": (
        Tuning(30, 2.0, 2.75), [Block(160, 500.0, 500.0), Block(12, 500.0, 527.0), Block(40, 527.0, 347.0),
                                Block(160, 347.0, 347.0)], [], None, {}),
    # Fix round 3's mutation run: plans that pin a rule no other plan of the suite reaches (found in its sweeps).
    "fix round 3: a lead started from a line beyond the rates, continued (8, x4, 3), v7 seed 7 plan 64": (
        Tuning(8, 4.0, 3.0), [Block(*b) for b in [
            (4, 219.25, 227.61903154103229), (40, 227.61903154103229, 124.70769012328651),
            (60, 519.25104329451, 1908.85071379392), (1, 1908.85071379392, 1907.4350749371097),
            (41, 1907.4350749371097, 1555.4557701431336), (16, 1555.4557701431336, 1418.0979926625582),
            (3, 1418.0979926625582, 1392.343409384951), (120, 1392.343409384951, 1127.2292030590315),
            (32, 1269.1672137087546, 1269.1672137087546), (1, 1269.1672137087546, 0.0), (120, 0.0, 0.0),
            (60, 1139.2292030590315, 1139.2292030590315)]],
        [Event(280, "offset", 0.95), Event(48, "offset", 0.95)], None, {}),
    "fix round 3: a falling state's floor raised after the line jumped up (40, x4, 1), v7 seed 8 plan 179": (
        Tuning(40, 4.0, 1.0), [Block(*b) for b in [
            (40, 403.0, 403.0), (8, 323.0, 323.0), (4, 323.0, 349.55899000115573), (4, 257.0, 257.0),
            (1, 97.4342788867583, 75.31940759995987), (120, 369.25, 369.25), (1, 384.5, 384.5),
            (40, 384.5, 445.49433207104255)]],
        [Event(190, "skip", 0.0)], None, {}),
    "fix round 3: a fallback dropped at an offset (15, x4, 4), seed 1001 plan 2521": (
        Tuning(15, 4.0, 4.0), [Block(*b) for b in [
            (20, 506.51659387927066, 506.51659387927066), (2, 506.51659387927066, 505.13452721116664),
            (14, 505.13452721116664, 495.460060534443), (44, 495.460060534443, 465.0545938361654),
            (8, 465.0545938361654, 431.41236653486635), (2, 431.41236653486635, 430.8474611472152),
            (2, 430.8474611472152, 346.71236297576473), (120, 406.71236297576473, 406.71236297576473),
            (4, 436.71236297576473, 436.71236297576473)]],
        [Event(87, "offset", 1.05), Event(112, "cap", 481.493915081583)], 121.53472927874702, {}),
    "fix round 3: a skip's new piece is no planned jump (20, x4, 1.5), seed 1005 plan 4020": (
        Tuning(20, 4.0, 1.5), [Block(*b) for b in [
            (1, 28.25, 49.80308669436697), (20, 0.0, 0.0), (4, 0.0, 497.73454392254337),
            (20, 497.73454392254337, 497.73454392254337), (2, 550.6046772183045, 523.3426414236085),
            (120, 177.00585100367658, 0.0), (1, 310.06503075759866, 305.7777026851627), (120, 591.75, 591.75),
            (40, 651.75, 651.75), (20, 681.75, 681.75)]],
        [Event(58, "skip", 0.0), Event(303, "skip", 0.0)], None, dict(m0=330.38969849293704)),
    # Fix round 4 (the f712g falsifier at bf00b2ad, and P10's tier a).
    "f712g 1: a chase into short falls, a lead due while the brake runs (30, x2, 2.75) (9.38 W above at bf00b2ad)": (
        Tuning(30, 2.0, 2.75), [Block(160, 5.0, 5.0), Block(1, 5.0, 0.0), Block(9, 0.0, 67.5), Block(2, 67.5, 40.5),
                                Block(2, 40.5, 25.5), Block(2, 25.5, 10.5), Block(40, 10.5, 0.0), Block(80, 0.0, 0.0)],
        [], None, {}),
    "f712g 2: a step up still landing when a step down comes, the defaults (X2 with no event at bf00b2ad)": (
        Tuning(20, 2.0, 2.0), [Block(80, 100.0, 100.0), Block(1, 100.0, 120.0), Block(2, 120.0, 120.0),
                               Block(1, 120.0, 127.5), Block(8, 127.5, 127.5), Block(1, 127.5, 120.0),
                               Block(2, 120.0, 120.0), Block(2, 120.0, 102.0), Block(80, 102.0, 102.0)], [], None, {}),
    "fix round 4: a 10-s rise at r↑ into a fall at 0.7·r↓ (50, x4, 4) (125.68 W above at bf00b2ad, P10 tier a)": (
        Tuning(50, 4.0, 4.0), [Block(160, 500.0, 500.0), Block(40, 500.0, 1000.0), Block(40, 1000.0, -400.0),
                               Block(160, -400.0, -400.0)], [], None, {}),
    "fix round 4: a 10-s rise at r↑ into a fall at 0.95·r↓ (5, x4, 4) (39.09 W above at bf00b2ad, P10 tier a)": (
        Tuning(5, 4.0, 4.0), [Block(160, 500.0, 500.0), Block(40, 500.0, 550.0), Block(40, 550.0, 360.0),
                              Block(160, 360.0, 360.0)], [], None, {}),
    "fix round 4: a fall beyond r↓ easing into one at 0.3·r↓, the defaults (P10 tier a's lead from a chase)": (
        Tuning(20, 2.0, 2.0), [Block(160, 800.0, 800.0), Block(16, 800.0, 560.0), Block(80, 560.0, 320.0),
                               Block(120, 320.0, 320.0)], [], None, {}),
    # Fix round 4's mutation run with the golden sums off: plans on which a property fails without a rule.
    "fix round 4: a line brake past its piece dives to 0 W (30, x4, 2), seed 1001 plan 9423": (
        Tuning(30, 4.0, 2.0), [Block(*b) for b in [
            (2, 486.90563416347084, 447.70794681147225), (20, 37.98539150410838, 7.4302301743404655),
            (8, 37.430230174340466, 37.430230174340466), (25, 37.430230174340466, 33.53124786451369),
            (152, 33.53124786451369, 9.825435420763958), (63, 9.825435420763958, 7.105427357601002e-15),
            (3, 599.2182241644892, 518.0341323140266), (3, 518.0341323140266, 436.85004046356363),
            (8, 1432.983788849087, 1432.983788849087), (2, 1432.983788849087, 0.0), (20, 0.0, 0.0),
            (2, 436.85004046356363, 382.7273125632558)]],
        [Event(177, "cap", 660.5835652527048), Event(211, "engage", 147.22536219511127)], 23.302327085781204,
        dict(m0=707.893106770744)),
    "fix round 4: the stop stands in after a jump onto a fall not seen before (23, x4, 3.75), all-tunings seed 166 plan 2214": (
        Tuning(23, 4.0, 3.75), [Block(*b) for b in [
            (1, 392.0, 397.6863221483188), (2, 397.6863221483188, 409.0589664449575),
            (1, 409.0589664449575, 414.7452885932753), (1, 467.24455205582785, 461.7010603487878),
            (1, 461.7010603487878, 456.1575686417496), (2, 456.1575686417496, 445.07058522767113),
            (40, 419.02353372518303, 0.0), (8, 258.75, 258.75), (8, 501.7448552596953, 502.68487663314147),
            (67, 236.31995943281674, 170.3473040911558), (146, 170.3473040911558, 26.585995436191798),
            (27, 26.585995436191798, 0.0), (40, 172.5, 172.5)]],
        [Event(269, "engage", 74.76029379295043)], None, dict(m0=438.618618370156)),
    "fix round 4: a 2-tick fall's line, ended, not taken for changed (26, x1, 1.5), the chase family": (
        Tuning(26, 1.0, 1.5), [Block(160, 5.0, 5.0), Block(1, 5.0, 0.0), Block(16, 0.0, 104.0), Block(2, 104.0, 92.3),
                               Block(4, 92.3, 79.3), Block(40, 79.3, 1.3), Block(80, 1.3, 1.3)], [], None, {}),
    "round 9: a 10-s fall at 1.5·r↓ easing into one at 0.3·r↓, the defaults (the lead's timing from a chase)": (
        Tuning(20, 2.0, 2.0), [Block(160, 900.0, 900.0), Block(40, 900.0, 300.0), Block(80, 300.0, 60.0),
                               Block(120, 60.0, 60.0)], [], None, {}),
    # Round 10 (the owner's ruling, 2026-12-14: no lag above a falling target, tier a anchored on any settled tick):
    # the 11 of 15 175 plans the stronger P10 failed on round 9's head, #813's two among them.
    "round 10: a fall steepening (8, x2.5, 2.5) after an offset, the floor's window ended at its vertex, guard 9001#875": (
        Tuning(8, 2.5, 2.5), [Block(160, 310, 310), Block(40, 310, 168.5895680645156), Block(20, 168.5895680645156, 92.5749832158172), Block(1, 92.5749832158172, 108.5447635689498), Block(1, 39.9375623536191, 39.9375623536191), Block(20, 39.9375623536191, 39.9375623536191), Block(20, 39.9375623536191, 39.9375623536191), Block(80, 39.9375623536191, 39.9375623536191)],
        [Event(159, 'offset', 0.9)], None, dict(m0=354.3527786355769)),
    "round 10: a fall into a 1-tick chased fall (10, x2.75, 1.25), the floor's window ended at its vertex, guard 9001#901": (
        Tuning(10, 2.75, 1.25), [Block(160, 495, 495), Block(3, 495, 486.3511627311575), Block(40, 486.3511627311575, 288.28943378725023), Block(1, 288.28943378725023, 232.82688087929063), Block(40, 232.82688087929063, 0.0), Block(20, 0.0, 0.0), Block(8, 0.0, 0.0), Block(80, 0.0, 0.0)],
        [], None, dict(m0=481.6434798311838)),
    "round 10: a fall steepening (15, x3.75, 2.75), the floor's window ended at its vertex, guard 9001#906": (
        Tuning(15, 3.75, 2.75), [Block(160, 345, 345), Block(2, 345, 345), Block(1, 345, 320.6451065453106), Block(1, 320.6451065453106, 320.6451065453106), Block(40, 320.6451065453106, 118.03032108833133), Block(20, 118.03032108833133, 0.0), Block(80, 0.0, 0.0)],
        [], None, {}),
    "round 10: #813: a chased 1-s rise between falls (11, x2, 2), no lead into the fall from below it, guard 9001#942": (
        Tuning(11, 2.0, 2.0), [Block(40, 416, 416), Block(1, 416, 357.25266002134515), Block(8, 357.25266002134515, 337.047503382628), Block(40, 337.047503382628, 256.60856771837035), Block(4, 256.60856771837035, 269.80856771837034), Block(20, 269.80856771837034, 226.8090218174924), Block(1, 226.8090218174924, 194.2180641966835), Block(1, 241.13203145393993, 241.13203145393993), Block(80, 241.13203145393993, 241.13203145393993)],
        [], None, {}),
    "round 10: #813: a lead after a jump down onto a slight fall to 0 W (42, x3.5, 2.5), P10b's reference under 0 W, guard 9001#1203": (
        Tuning(42, 3.5, 2.5), [Block(40, 127, 127), Block(40, 127, 0.0), Block(16, 0.0, 117.6), Block(1, 117.6, 117.6), Block(1, 117.6, 114.33119682580096), Block(20, 114.33119682580096, 114.33119682580096), Block(8, 0.960418322478958, 0.960418322478958), Block(8, 0.960418322478958, 0.0), Block(80, 0.0, 0.0)],
        [Event(74, 'skip', 0.0)], None, {}),
    "round 10: a fall into a 1-tick chased fall (11, x3.0, 1.25), the floor's window ended at its vertex, guard 9001#5849": (
        Tuning(11, 3.0, 1.25), [Block(160, 580, 580), Block(40, 580, 448.4581040975595), Block(1, 448.4581040975595, 424.10596497567326), Block(20, 424.10596497567326, 358.23169101863937), Block(80, 358.23169101863937, 358.23169101863937)],
        [], None, {}),
    "round 10: a fall into a chased fall easing out (8, x3.0, 2.0), the floor's window ended at its vertex, rand 585#515": (
        Tuning(8, 3.0, 2.0), [Block(108, 407.1307657884549, 243.13548314237616), Block(66, 243.13548314237616, 142.91614374754948), Block(66, 142.91614374754948, 42.696804352723575), Block(20, 42.696804352723575, 4.848758516163635), Block(72, 4.848758516163635, 570.8459267984651), Block(24, 570.8459267984651, 759.5116495592322), Block(144, 759.5116495592322, 1891.5059861238344), Block(56, 1891.5059861238344, 1577.8286694513574), Block(61, 1577.8286694513574, 1236.1444495045494), Block(123, 1236.1444495045494, 547.174628956072), Block(2, 547.174628956072, 524.3348023431157), Block(108, 524.3348023431157, 288.38414128871267), Block(59, 288.38414128871267, 159.48516904603198), Block(73, 159.48516904603198, 0.0), Block(240, 529.75, 529.75)],
        [], None, {}),
    "round 10: a chased rise entered by a jump, then a fall (30, x1.25, 1.0): P10's chase anchored across the jump, rand 585#792": (
        Tuning(30, 1.25, 1.0), [Block(60, 441.56045005261944, 638.1035057875715), Block(4, 466.7309720456, 539.670530767989), Block(3, 539.670530767989, 594.3751998097828), Block(1, 594.3751998097828, 612.6100894903796), Block(30, 612.6100894903796, 420.69241950251603), Block(7, 420.69241950251603, 375.91162983868213), Block(3, 375.91162983868213, 356.71986283989486), Block(4, 1461.48980676539, 1461.48980676539), Block(1, 1461.48980676539, 239.8491231071392), Block(20, 239.8491231071392, 239.8491231071392), Block(60, 266.71986283989486, 266.71986283989486)],
        [Event(146, 'skip', 0.0), Event(166, 'skip', 0.0)], None, {}),
    "round 10: a slow fall into a 393 W jump down (30, x1, 2), the floor's window ended before the jump, rand 585#848": (
        Tuning(30, 1.0, 2.0), [Block(2, 397.3402020699784, 397.3402020699784), Block(120, 590.75, 590.75), Block(155, 590.75, 597.8154128836434), Block(42, 597.8154128836434, 599.7299118585673), Block(43, 599.7299118585673, 601.6899941424165), Block(40, 601.6899941424165, 582.577100775786), Block(19, 189.90038871605068, 174.8666079426968), Block(140, 174.8666079426968, 64.09138119166663), Block(81, 64.09138119166663, 0.0), Block(20, 0.0, 113.73605148460759), Block(20, 0.0, 0.0), Block(1, 0.0, 170.89773379803535), Block(60, 170.89773379803535, 170.89773379803535), Block(14, 113.73605148460759, 193.3512875238323), Block(6, 193.3512875238323, 227.47210296921344), Block(240, 257.47210296921344, 257.47210296921344), Block(8, 77.47210296921344, 77.47210296921344)],
        [Event(692, 'engage', 14.505919377090937)], 162.0527289398532, {}),
    "round 10: a slow fall into a jump down (30, x3.0, 2.0), the floor's window ended before the jump, rand 585#1045": (
        Tuning(30, 3.0, 2.0), [Block(8, 1284.3012749837103, 1284.3012749837103), Block(2, 1284.3012749837103, 0.0), Block(120, 0.0, 0.0), Block(20, 175.5, 146.24999999999974), Block(29, 146.24999999999974, 103.83749999999938), Block(71, 103.83749999999938, 0.0), Block(1, 306.0, 306.0), Block(120, 410.3745588327645, 337.54016361024253), Block(20, 139.5726740918449, 0.0), Block(40, 0.0, 0.0)],
        [Event(147, 'skip', 0.0), Event(158, 'skip', 0.0)], None, dict(m0=685.2204984292521)),
    "round 10: a chased rise entered by a jump, then a fall (15, x2.0, 1.5): P10's chase anchored across the jump, rand 585#1877": (
        Tuning(15, 2.0, 1.5), [Block(2, 217.0, 203.21187485865616), Block(20, 203.21187485865616, 117.18980850555516), Block(40, 72.18980850555516, 72.18980850555516), Block(1, 72.18980850555516, 84.6310608467519), Block(5, 84.6310608467519, 146.83732255273063), Block(20, 0.0, 0.0), Block(80, 0.0, 222.94256753777177), Block(20, 222.94256753777177, 222.94256753777177), Block(2, 146.83732255273063, 171.7198272351218), Block(40, 171.7198272351218, 0.0), Block(20, 565.9709709418975, 611.1953844555788), Block(4, 633.6953844555788, 633.6953844555788)],
        [], None, {}),
    "round 10: a 1-tick chased fall through the cap (30, x1.25, 1.0): P10's chase reference started on the line under the cap, rand 7#1814": (
        Tuning(30, 1.25, 1.0), [Block(60, 233.73595768226062, 233.73595768226062), Block(8, 323.7359576822606, 323.7359576822606), Block(20, 323.7359576822606, 733.2992666415784), Block(1, 733.2992666415784, 706.3763438868712), Block(18, 706.3763438868712, 221.7637343021502), Block(1, 221.7637343021502, 194.8408115474441), Block(4, 194.8408115474441, 191.7358401883431), Block(240, 191.7358401883431, 5082.747978571117)],
        [Event(124, 'skip', 0.0), Event(333, 'skip', 0.0), Event(91, 'offset', 0.9)], None, dict(m0=204.98110305118445)),
    "round 10: a chased fall through the cap at the plan's start (40, x2.0, 3.0): P10's chase reference started on the line under the cap, rand 586#1470": (
        Tuning(40, 2.0, 3.0), [Block(8, 579.5868521648443, 181.1447016581327), Block(40, 181.1447016581327, 0.0), Block(40, 0.0, 1586.9168818682579), Block(240, 95.5, 95.5), Block(4, 0.0, 0.0), Block(20, 0.0, 320.82183704468696), Block(20, 320.82183704468696, 320.82183704468696), Block(54, 401.4400961894743, 843.8145880417824), Block(52, 843.8145880417824, 1269.804839455117), Block(14, 1269.804839455117, 1384.4945225279375)],
        [Event(298, 'engage', 130.44862582803583), Event(47, 'cap', 309.6319439686592)], None, dict(m0=497.44508275302)),
    "round 10: a steep fall's jump down onto a slow fall (37, x2.0, 1.75): tier a's jump reference bottoms under P9's envelope, all-tunings 166#1501": (
        Tuning(37, 2.0, 1.75), [Block(14, 461.0950844689207, 295.2317298503007), Block(1, 295.2317298503007, 283.3843473775429), Block(5, 283.3843473775429, 224.14743501374903), Block(240, 221.07357547289007, 0.0), Block(10, 241.61005480404373, 497.7396725444691), Block(5, 497.7396725444691, 625.804481414682), Block(45, 625.804481414682, 1778.3877612466001), Block(120, 1746.0127612466001, 1746.0127612466001), Block(2, 225.61919147610016, 225.61919147610016), Block(4, 464.8418413017286, 391.9246382437489), Block(1, 424.2996382437489, 424.2996382437489), Block(240, 580.5, 580.5)],
        [], None, dict(m0=400.7961176489505)),
    "round 10: a chased rise into a fall, a jump down 20 ticks on (8, x2.75, 3.5): the floor's window crossed it from a rising state, all-tunings 166#3262": (
        Tuning(8, 2.75, 3.5), [Block(2, 174.0, 181.57767867305137), Block(20, 181.57767867305137, 170.5748109249865), Block(60, 0.6537361793729435, 0.6537361793729435), Block(2, 3.811829655535126, 8.574415649752572), Block(1, 8.574415649752572, 10.955708646860911), Block(5, 10.955708646860911, 22.862173632404968), Block(77, 152.16079300093688, 54.524284158669616), Block(8, 54.524284158669616, 44.38023129193984), Block(35, 44.38023129193984, 0.0), Block(60, 0.0, 0.0), Block(4, 404.0, 404.0), Block(2, 313.6535658893048, 309.8656156670608)],
        [], None, dict(m0=612.0822721604372)),
    "round 10: the step family's 8-tick step (20, x2, 1.5), cf 0.95, bf 6: a step that ends higher probed as falling is cut by X2 with no event (fix round 4's rule removed, 65 sweep plans)": (
        Tuning(20, 2.0, 1.5), [Block(80, 100.0, 100.0), Block(1, 100.0, 115.0), Block(2, 115.0, 115.0), Block(1, 115.0, 145.0), Block(8, 145.0, 145.0), Block(1, 145.0, 135.5), Block(2, 135.5, 135.5), Block(2, 135.5, 117.5), Block(80, 117.5, 117.5)],
        [], None, {}),
    "round 10: a jump up to 1459 W and a 1-tick fall to 156 W (10, x3, 3): a fallback onto an ended piece taken for one an event changed, cut by X2 with no event, rand 9#1638": (
        Tuning(10, 3.0, 3.0), [Block(40, 350.5, 350.5), Block(8, 380.5, 380.5), Block(1, 380.5, 374.4879526947293), Block(4, 1459.4612208219596, 1459.4612208219596), Block(1, 1459.4612208219596, 155.9197004222269), Block(20, 155.9197004222269, 155.9197004222269)],
        [], None, dict(m0=608.3347379218707)),
}
FINDINGS.update(FIX)
GOLDEN_PLANS.update(FIX)


def randoms(rep: Report, n: int, report: bool, seed: int = 585):
    rng = random.Random(seed)
    ticks = recalcs = 0
    for i in range(n):
        t = rng.choice(GRID)
        blocks, events = random_plan_v7(rng, t)
        origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
        tr = run(blocks, events, t=t, origin=origin, m0=rng.choice([2000.0, rng.uniform(200, 800)]))
        if tr.y:
            check(tr, t, rep, f"random#{i} {t} {blocks} {events} origin {origin}", tr.y[0])
            ticks += len(tr.y)
            recalcs += tr.recalcs
            # P8 (round 19): every input valid, the easer is never held and the status never raised (check_status).
            if any(tr.held) or any(tr.invalid):
                rep.fail(f"random#{i} seed {seed}: P8 held {sum(tr.held)} ticks with every input valid")
    if report:
        print(f"Random plans, seed {seed}: {n} plans, {ticks} ticks, every property checked on every tick;"
              f" {recalcs} trajectories computed, none refused, none held (P8)")


def cap_valid(x: float) -> bool:
    return not (math.isnan(x) or x == -math.inf)


def fall_family_plans() -> list:
    """The f712f falsifier's grids (its sp.py and rv.py), as (name, tuning, blocks): a 1-tick step of d W, a level held
    p ticks and a fall at fr·r↓ (sp); a rise at a·r↑ for n1 ticks, or a jump up of a W, into a fall at fd·r↓ for n2
    ticks (rv)."""
    plans = []
    for rise, factor, ease in [(20, 2.0, 2.0), (30, 2.0, 2.75), (10, 1.5, 2.0), (50, 4.0, 4.0), (40, 1.0, 1.0),
                               (15, 3.0, 3.0), (8, 1.25, 1.5)]:
        t = Tuning(rise, factor, ease)
        for d in (0.6, 2.0, 7.5, 20.0, 60.0):
            for p in (1, 2, 3, 4, 8):
                for fr in (0.5, 0.8, 0.9, 0.95, 0.99):
                    y1 = 1500.0 - d
                    y2 = y1 - fr * t.r_dn * 80 * DT
                    plans.append((f"sp {t} d={d} p={p} fr={fr}", t, [
                        Block(40, 1500.0, 1500.0), Block(1, 1500.0, y1), Block(p, y1, y1), Block(80, y1, y2),
                        Block(120, y2, y2)]))
    for rise, factor, ease in [(20, 2.0, 2.0), (50, 1.0, 2.0), (30, 2.0, 2.75), (10, 1.5, 2.0), (50, 4.0, 4.0),
                               (40, 1.0, 1.0), (8, 1.25, 1.5), (5, 4.0, 4.0)]:
        t = Tuning(rise, factor, ease)
        for kind in ("rev", "jump"):
            for a in ((0.3, 0.9, 1.0) if kind == "rev" else (5.0, 30.0, 100.0)):
                for n1 in ((4, 12, 40) if kind == "rev" else (0,)):
                    for fd in (0.3, 0.7, 0.95, 0.99):
                        for n2 in (2, 8, 40):
                            if kind == "rev":
                                y1 = 500.0 + a * t.r_up * n1 * DT
                                bl = [Block(160, 500.0, 500.0), Block(n1, 500.0, y1)]
                            else:
                                y1 = 500.0 + a
                                bl = [Block(160, 500.0, 500.0)]
                            y2 = y1 - fd * t.r_dn * n2 * DT
                            plans.append((f"rv {t} {kind} a={a} n1={n1} fd={fd} n2={n2}", t,
                                          bl + [Block(n2, y1, y2), Block(160, y2, y2)]))
    return plans


# Every valid tuning (§7.2: rise 5-50 W/s, factor and ease on the 0.25 grid, r↓ ≥ 20 W/s), for the families and the
# fuzz below (fix round 4: GRID's 204 tunings missed (25, x1.5, 2.5) and (35, x2, 3), where the f712g falsifier found P10
# failures).
ALL_TUNINGS = [Tuning(r, f / 4, e / 4) for r in range(5, 51) for f in range(4, 17) for e in range(4, 17)
               if Tuning(r, f / 4, e / 4).valid()]
FAMILY_STRIDE = 12   # the suite runs every 12th plan of each family; --families runs them all


def step_family_plans() -> list:
    """The f712g falsifier's step shape (blocker 2), on every GRID tuning: a level, a 1-tick step up of rise·τ/2, held
    2 ticks, a 1-tick step up beyond r↑ (0.75 to 6 ticks' worth of r↑), held q ticks, a 1-tick step down at cf·r↓, held
    2 ticks, a 2-tick fall at 0.9·r↓, a level. The second step's landing is still rising when the step down comes:
    a plan that unwinds its curvature ends a tick higher while its slope turns negative (X2's own test)."""
    plans = []
    for t in GRID:
        for q in (4, 8, 12):
            for cf in (0.5, 0.75, 0.95):
                for bf in (0.75, 1.5, 3.0, 6.0):
                    y0 = 100.0
                    y1 = y0 + 0.5 * t.rise * t.ease
                    y2 = y1 + bf * t.r_up * DT
                    y3 = y2 - cf * t.r_dn * DT
                    y4 = y3 - 0.9 * t.r_dn * 2 * DT
                    plans.append((f"steps {t} q={q} cf={cf} bf={bf}", t, [
                        Block(80, y0, y0), Block(1, y0, y1), Block(2, y1, y1), Block(1, y1, y2), Block(q, y2, y2),
                        Block(1, y2, y3), Block(2, y3, y3), Block(2, y3, y4), Block(80, y4, y4)]))
    return plans


def chase_family_plans() -> list:
    """The f712g falsifier's chase into short falls (blocker 1), on an eighth of every valid tuning (seeded): a level,
    a 1-tick drop to 0 W, a rise at r↑ for n ticks (chased), a 2-tick fall at fa·r↓, a 4-tick fall at 0.5·r↓, a fall at
    g·r↓ over 10 s (a fall that eases, led into from the brake), a level."""
    plans, rng = [], random.Random(4712)
    for t in ALL_TUNINGS:
        if rng.random() > 0.12:
            continue
        for n in (4, 9, 16):
            for fa in (0.6, 0.9):
                for g in (0.02, 0.3):
                    top = t.r_up * n * DT
                    y1 = top - fa * t.r_dn * 2 * DT
                    y2 = y1 - 0.5 * t.r_dn * 4 * DT
                    if y2 <= 1:
                        y2 = max(y1 * 0.5, 1.0)
                    y3 = max(y2 - g * t.r_dn * 40 * DT, 0.0)
                    plans.append((f"chase {t} n={n} fa={fa} g={g}", t, [
                        Block(160, 5.0, 5.0), Block(1, 5.0, 0.0), Block(n, 0.0, top), Block(2, top, y1),
                        Block(4, y1, y2), Block(40, y2, y3), Block(80, y3, y3)]))
    return plans


def families(rep: Report, report: bool, stride: int = FAMILY_STRIDE, fuzz: int = 300):
    """Fix round 4's families (f712g): the step family and the chase family (every `stride`-th plan; all with
    --families), and random plans (random_plan_v7) over every valid tuning (seed 166), every property on each."""
    plans = step_family_plans()[::stride] + chase_family_plans()[::stride]
    for name, t, blocks in plans:
        tr = run(blocks, [], t=t)
        check(tr, t, rep, "family: " + name, tr.y[0])
    rng = random.Random(166)
    for i in range(fuzz * (12 if stride == 1 else 1)):
        t = rng.choice(ALL_TUNINGS)
        blocks, events = random_plan_v7(rng, t)
        origin = rng.uniform(0, 300) if rng.random() < 0.3 else None
        m0 = rng.choice([2000.0, rng.uniform(200, 800)])
        tr = run(blocks, events, t=t, origin=origin, m0=m0)
        if tr.y:
            check(tr, t, rep, f"all-tunings random#{i} seed 166 {t} {blocks} {events} origin {origin} m0 {m0}", tr.y[0])
    if report:
        print(f"Fix round 4's families: {len(plans)} plans of the step and chase families (every {stride}th), "
              f"{fuzz * (12 if stride == 1 else 1)} random plans over all {len(ALL_TUNINGS)} valid tunings")


def p10_old_bound(tr: Trace, t: Tuning, kv: int):
    """9fc7d70e's P10 (fix round 2) at the vertex kv, where it judged: (height bound with ε, time bound in ticks), else
    None. Its domain: a joined vertex where the slope falls (s2 < s1 < r↑, −r↓ < s2 < 0), the command on the line in
    force and moving with it at the tick before the earliest lead start; a fall that starts or steepens is bounded by
    Δs·T/8 + ε and T, a reversal by |s2|·T' + ε and ramp_bound. P10's self-test holds the new tier a to it there."""
    k0, s2, last, jumped = tr.piece[kv]
    if k0 != kv or jumped:
        return None
    p0, s1, _, _ = tr.piece[kv - 1]
    if not (s2 < s1 and s2 < 0 and -t.r_dn < s2 and s1 < t.r_up):
        return None
    ds = s1 - s2
    T = ds / t.a_max + t.a_max / t.j_max
    ks = kv - (int(math.ceil(T / 2 / DT)) + 1)
    if ks < 1 or p0 > ks - 1:
        return None
    j = ks - 1
    if abs(tr.y[j] - tr.r[j]) > EPS or abs(tr.v[j] - s1) > 1e-6 or abs(tr.a[j]) > 1e-5:
        return None
    y0, v0, a0 = tr.y[kv - 1], tr.v[kv - 1], tr.a[kv - 1]
    if s1 <= 0:
        return ds * T / 8 + EPS, int(math.ceil(T / DT)) + 1
    v_eff = abs(v0 - s2) + a0 * a0 / (2 * t.j_max)
    return (abs(s2) * (abs(a0) / t.j_max + v_eff / t.a_max + t.a_max / t.j_max) + EPS,
            int(math.ceil(ramp_bound(t, (tr.r[kv] - s2 * DT) - y0, v0, a0, s2) / DT)))


def fall_lag(rep: Report, report: bool):
    """P10's own test (fix rounds 3 and 4, f712e, f712f, f712g): every plan of the f712f falsifier's grids passes every
    property; for each tier, P10 with half its height above ε, or half its time bound, fails on some of them (its bounds
    are reached: f712f N2); where 9fc7d70e's P10 judged, tier a's bounds are never looser than it (fix round 4: not
    weaker on the old domain); f712e's leads with the command held 1 s at the vertex fail; a trace that is tier a's or
    tier b's own reference passes."""
    n = 0
    half = {(tier, w): 0 for tier in "ab" for w in "ht"}
    judged = {"a": 0, "b": 0}
    old_n = old_h = old_t = 0
    for name, t, blocks in fall_family_plans():
        tr = run(blocks, [], t=t)
        check(tr, t, rep, "P10 grid: " + name, tr.y[0])
        rec: list = []
        check_fall_lag(tr, t, Report(), name, record=rec)
        for tier, k0, height, k_end, kind in rec:
            judged[tier] += 1
            old = p10_old_bound(tr, t, k0) if tier == "a" else None
            if old is not None:
                old_n += 1
                if height + EPS > old[0] + TOL:
                    rep.fail(f"P10 self-test: {name} k={k0}: tier a's height bound {height + EPS:.2f} W looser than "
                             f"9fc7d70e's {old[0]:.2f} W")
                    old_h += 1
                if k_end > k0 + old[1]:
                    rep.fail(f"P10 self-test: {name} k={k0}: tier a's time bound {(k_end - k0) * DT:.2f} s looser than "
                             f"9fc7d70e's {old[1] * DT:.2f} s")
                    old_t += 1
        for tier in "ab":
            for w, kw in (("h", dict(scale_h=0.5)), ("t", dict(scale_t=0.5))):
                r = Report()
                check_fall_lag(tr, t, r, name, tiers=tier, **kw)
                half[(tier, w)] += bool(r.fails)
        n += 1
    for (tier, w), c in half.items():
        if not c:
            rep.fail(f"P10 self-test: tier {tier}: half its {'height' if w == 'h' else 'time'} bound fails none of {n}"
                     " grid plans (a bound never reached is loose)")
    if not old_n:
        rep.fail("P10 self-test: no vertex of the grids in 9fc7d70e's domain (the comparison tests nothing)")
    # Tier a's bound is the reference's own (fix round 4): a trace 1 W over it (the line plus the reference's height
    # plus ε + 1 W over the fall) fails tier a, on the grids and on fix round 4's own plans, for every kind of reference
    # (a reference loosened by more than 1 W, e.g. a reversal's turn taken at the vertex, lets it pass).
    kinds: dict = {}
    anchored_n = 0
    plans = [(name, t, blocks, [], None, {}) for name, t, blocks in fall_family_plans()[::4]]
    plans += [(name,) + spec for name, spec in FIX.items() if name.startswith(("fix round 4", "f712g", "f712f"))]
    for name, t, blocks, events, origin, kw in plans:
        tr = run(blocks, events, t=t, origin=origin, **kw)
        rec: list = []
        check_fall_lag(tr, t, Report(), name, tiers="a", record=rec)
        for _, k0, height, _, kind in rec:
            last = tr.piece[k0][2]
            raised = Trace(**{f: getattr(tr, f) for f in tr.__dataclass_fields__})
            raised.y = tr.y[:k0] + [tr.r[k] + height + EPS + 1.0 for k in range(k0, last + 1)] + tr.y[last + 1:]
            r = Report()
            check_fall_lag(raised, t, r, name, tiers="a")
            kinds[kind] = kinds.get(kind, 0) + 1
            if not r.fails:
                rep.fail(f"P10 self-test: {name} k={k0}: a trace 1 W over tier a's bound ({kind}) passes")
            # The owner's ruling of 2026-12-14 (round 10): anchored on any settled tick since the piece began, not only
            # at the reference's start. The same raised trace, 5 W above the line on the reference's start tick alone
            # (settled before it), still fails tier a: its reference starts from the plan's state, not the command's.
            for tier, kind2, ks, _, _ in p10_entries(tr, t, k0):
                if (tier != "a" or ks <= tr.piece[ks][0] or ks >= k0 or tr.events[ks] or tr.reset[ks] or tr.held[ks]
                        or not (abs(tr.y[ks - 1] - tr.r[ks - 1]) <= EPS and abs(tr.v[ks - 1] - tr.v[ks]) <= 1e-6
                                and abs(tr.a[ks - 1]) <= 1e-5)):
                    continue
                off = Trace(**{f: getattr(raised, f) for f in raised.__dataclass_fields__})
                off.y = raised.y[:ks] + [raised.y[ks] + 5.0] + raised.y[ks + 1:]
                r = Report()
                check_fall_lag(off, t, r, name, tiers="a")
                anchored_n += 1
                if not r.fails:
                    rep.fail(f"P10 self-test: {name} k={k0}: a trace 1 W over tier a's bound ({kind2}), 5 W off the "
                             f"line on its start tick k={ks} only, passes (anchored at the start alone, or from the "
                             f"command's state)")
    for kind in ("a lead", "a jump", "a reversal from a chase", "a lead from a chase"):
        if not kinds.get(kind):
            rep.fail(f"P10 self-test: no tier-a reference of kind {kind!r} raised and checked")
    if not anchored_n:
        rep.fail("P10 self-test: no tier-a reference off the line on its start tick checked (the ruling tests nothing)")
    cases = [(name, spec) for name, spec in FIX.items() if name.startswith("f712e: a") and "jump" not in name]
    own_n = 0
    for name, (t, blocks, events, origin, kw) in cases:
        tr = run(blocks, events, t=t, origin=origin, **kw)
        kv = next(k for k in range(1, len(tr.y)) if tr.piece[k][0] == k and tr.piece[k][1] < 0)
        lag = Trace(**{f: getattr(tr, f) for f in tr.__dataclass_fields__})
        lag.y = tr.y[:kv] + [tr.y[kv - 1]] * 4 + [y + (tr.y[kv - 1] - tr.y[kv + 3]) for y in tr.y[kv + 4:]]
        for tier in "ab":
            r = Report()
            check_fall_lag(lag, t, r, name, tiers=tier)
            if not r.fails:
                rep.fail(f"P10 self-test: {name}: a command held 1 s at the vertex passes tier {tier}")
        # The reference itself passes: the trace replaced by each tier's reference path from its start (a bound tighter
        # than the reference would fail it).
        last = tr.piece[kv][2]
        for tier, kind, ks, path, _ in p10_entries(tr, t, kv):
            own = Trace(**{f: getattr(tr, f) for f in tr.__dataclass_fields__})
            own.y = tr.y[:ks + 1] + [path.at(k)[0] for k in range(ks + 1, last + 1)] + tr.y[last + 1:]
            r = Report()
            check_fall_lag(own, t, r, name, tiers=tier)
            own_n += 1
            if r.fails or r.fall_lag != 1:
                rep.fail(f"P10 self-test: {name}: tier {tier}'s own reference fails ({r.fails[:1]}, judged {r.fall_lag})")
    if report:
        print(f"P10 (fix round 4): the f712f grids, {n} plans, every property; tier a judged {judged['a']} vertices, "
              f"tier b {judged['b']}; half the height bound fails on {half[('a', 'h')]} plans (tier a) and "
              f"{half[('b', 'h')]} (tier b), half the time bound on {half[('a', 't')]} and {half[('b', 't')]}; "
              f"tier a never looser than 9fc7d70e's P10 on the {old_n} vertices it judged; {len(cases)} of f712e's "
              f"leads fail held 1 s at the vertex in both tiers, and {own_n} references pass as their own trace; traces "
              f"1 W over tier a's bound fail ({', '.join(f'{k} {v}' for k, v in sorted(kinds.items()))})")


def above(rep: Report, report: bool):
    """Round 14 (f625i): P7 on every line, the plan or cap not a number, and a cap below 0 W.
    1. The falsifier's repro: a -50 % offset onto a 300 -> 350 W ramp over 300 s at the defaults. Rounds
       1-13 held 303 W for the remaining 280 s, the line at 152 W; the command comes down within P7's bound.
    2. A sweep over slopes, rising and falling, down to s -> 0+ and 0- and up to 0.99 of the rates, over
       the defaults, the bound corners and a sixth of the grid: a downward offset (x0.5, x0.8) or a cap
       drop on the ramp; every property holds, P7 on the ramp included (check_above).
    3. A line or cap that is not a number (NaN, ±inf in a block or an offset; a NaN or -inf cap): X5,
       the status on every such tick, the output finite and in [0, the last valid cap], normal planning
       again once the plan is valid.
    4. A cap below 0 W: the output stays in [0, max(M, 0)] (round 13 sent M: the 0 W cut ran before the cap's).
    5. The check itself: check_above fails a trace that holds above a rising line."""
    tr = run([steady(300, 5), ramp(300, 350, 300)], [Event(100, "offset", 0.5)])
    r1 = Report()
    check(tr, DEFAULT, r1, "f625i: -50 % onto a 300 -> 350 W ramp", tr.y[0])
    for f in r1.fails:
        rep.fail(f)
    rep.above_checked += r1.above_checked
    above_s = sum(1 for k in range(100, len(tr.y)) if tr.y[k] > tr.r[k] + EPS) * DT
    if r1.above_checked != 1 or above_s > 10.0:
        rep.fail(f"f625i: P7 checked {r1.above_checked} times, {above_s:.2f} s above the line (expected 1, under 10 s)")
    # 2. The slope sweep.
    n = checked = 0
    for t in [DEFAULT] + CORNERS + GRID[::6]:
        fr = [1e-4, 1e-3, 0.01, 0.05, 0.2, 0.5, 0.8, 0.99]
        for s in [f * t.r_up for f in fr] + [-f * t.r_dn for f in fr]:
            d = min(120.0, 1200.0 / abs(s))
            bl = [steady(1500, 5), ramp(1500, 1500 + s * d, d), steady(1500 + s * d, 10)]
            ke = 20 + max(1, int(d / DT) // 4)
            for ev in ([Event(ke, "offset", 0.5)], [Event(ke, "offset", 0.8)], [Event(ke, "cap", 1500 + s * ke * DT * 0.5 - 400)]):
                r2 = Report()
                tr = run(bl, ev, t=t, m0=4000.0)
                check(tr, t, r2, f"above sweep {t} s {s:+.4g} W/s {ev}", tr.y[0])
                for f in r2.fails:
                    rep.fail(f)
                n += 1
                checked += r2.above_checked
    rep.above_checked += checked
    if checked < n // 2:
        rep.fail(f"above sweep: P7 checked on {checked} of {n} plans (the sweep tests nothing)")
    # 3. Not a number.
    nan, inf = math.nan, math.inf
    cases = [("a NaN offset", [steady(200, 10), ramp(200, 260, 30)], [Event(40, "offset", nan), Event(60, "offset", 1.0)], 40, 60),
             ("an inf offset", [steady(200, 10), ramp(200, 260, 30)], [Event(40, "offset", inf), Event(60, "offset", 1.0)], 40, 60),
             ("a NaN cap", [steady(200, 10), steady(300, 30)], [Event(30, "cap", nan), Event(70, "cap", 250.0)], 30, 70),
             ("a -inf cap", [steady(200, 10), steady(300, 30)], [Event(30, "cap", -inf), Event(70, "cap", 250.0)], 30, 70),
             ("a NaN block", [steady(200, 10), Block(20, nan, nan), steady(150, 20)], [], 0, 60),
             ("an inf block", [steady(200, 10), Block(20, 200.0, inf), steady(150, 20)], [], 0, 60)]
    for name, bl, ev, k0, k1 in cases:
        tr = run(bl, ev, t=DEFAULT, m0=400.0)
        caps = [400.0] + [e.value for e in ev if e.kind == "cap" and not math.isnan(e.value) and e.value != -inf]
        bad = [k for k in range(len(tr.y)) if not (math.isfinite(tr.y[k]) and 0.0 <= tr.y[k] <= max(caps) + 1e-9)]
        if (bad or not all(tr.held[k0:k1]) or not all(tr.invalid[k0:k1])
                or any(tr.exc[k] != "X5" for k in range(k0, k1))):
            rep.fail(f"not a number, {name}: output out of range at {bad[:3]}, held {sum(tr.held[k0:k1])}/{k1 - k0}"
                     f" ticks {k0}..{k1 - 1}")
        if k1 < len(tr.y) and any(tr.held[k1 + 1:]):
            rep.fail(f"not a number, {name}: still held after the plan is valid again (from tick {k1})")
    # Round 15 (f625j): a valid cap takes effect whatever the fault state (a cap drop during a NaN or inf offset or with
    # a NaN block ahead was never applied: 62.5, 57 and 25 s above M), the output in [0, M] on every tick.
    for name, bl, ev, k0 in (("a NaN offset, cap 100 W", [steady(300, 10), steady(300, 40), steady(150, 20)],
                              [Event(20, "offset", nan), Event(30, "cap", 100.0)], 30),
                             ("an inf offset, cap 50 W", [steady(250, 60)], [Event(8, "offset", inf), Event(12, "cap", 50.0)], 12),
                             ("a NaN block ahead, cap 100 W", [steady(300, 10), Block(20, nan, nan), steady(300, 20)],
                              [Event(20, "cap", 100.0)], 20)):
        tr = run(bl, ev, t=DEFAULT, m0=400.0)
        bad = [k for k in range(len(tr.y)) if not (math.isfinite(tr.y[k]) and 0.0 <= tr.y[k] <= tr.m[k] + 1e-9)]
        if bad or tr.y[k0] > tr.m[k0] + 1e-9 or not tr.held[k0]:
            rep.fail(f"cap during a fault, {name}: output outside [0, M] on ticks {bad[:3]} (y {tr.y[bad[0]] if bad else ''},"
                     f" M {tr.m[bad[0]] if bad else ''}), held at the cap {tr.held[k0]}")
    # A state that is not a number (origin, engagement, initial value or slope; a NaN first block): the output a
    # number in [0, M] on every tick, the status raised.
    for name, bl, ev, kw in (("a NaN y0", [steady(200, 10)], [], dict(y0=nan)), ("a NaN v0", [steady(200, 10)], [], dict(v0=nan)),
                             ("a NaN origin", [steady(200, 10)], [], dict(origin=nan)),
                             ("an inf origin", [steady(200, 10)], [], dict(origin=inf)),
                             ("a NaN engagement", [steady(200, 20)], [Event(10, "engage", nan)], {}),
                             ("an inf engagement", [steady(200, 20)], [Event(10, "engage", -inf)], {}),
                             ("a NaN first block", [Block(8, nan, nan), steady(200, 10)], [], {})):
        tr = run(bl, ev, t=DEFAULT, **kw)
        bad = [k for k in range(len(tr.y)) if not (math.isfinite(tr.y[k]) and math.isfinite(tr.v[k]) and math.isfinite(tr.a[k])
                                                   and 0.0 <= tr.y[k] <= tr.m[k] + 1e-9)]
        if bad or not any(tr.held) or not any(tr.invalid):
            rep.fail(f"state not a number, {name}: output not a number or out of range on ticks {bad[:3]},"
                     f" held {sum(tr.held)} ticks")
    # A cap drop below a command falling fast (f625j, also at 3ace732): the command steps to M and settles there,
    # never below it (it fell to 0 W, X4, and climbed back); X3's slope change within max(r↑, r↓) + a_max·Δt.
    t15 = Tuning(50, 4.0, 4.0)
    for sl, cap in ((-100.0, 20.0), (-100.0, 60.0), (-100.0, 5.0), (-180.0, -300.0), (-180.0, 0.0), (-100.0, 0.0)):
        d = min(200.0, 1500 / abs(sl))
        bl = [steady(1600, 5), ramp(1600, 1600 + sl * d, d), steady(1600 + sl * d, 30)]
        tr = run(bl, [Event(60, "cap", cap)], t=t15, m0=6000.0)
        r8 = Report()
        check(tr, t15, r8, f"cap {cap} W under a {sl} W/s fall {t15}", tr.y[0])
        for f in r8.fails:
            rep.fail(f)
        if min(tr.y[60:]) < max(cap, 0.0) - 1e-9:
            rep.fail(f"cap {cap} W under a {sl} W/s fall: the command undershoots the cap to {min(tr.y[60:]):.2f} W")
    # A cap that is not a number, then a valid one: the checks judge against the cap in force (round 15: P2/X3 were
    # reported against M = NaN), and the output is in range.
    for cap in (0.0, 150.0):
        tr = run([steady(200, 10), steady(300, 30)], [Event(20, "cap", nan), Event(30, "cap", cap)], t=DEFAULT)
        r9 = Report()
        check(tr, DEFAULT, r9, f"a NaN cap, then {cap} W", tr.y[0])
        for f in r9.fails:
            rep.fail(f)
    # Round 16 (f625k). The input layer: several events on one tick, for each input the last valid value wins and any
    # invalid one raises the fault (a NaN cap after a valid one on the same tick kept 300 W against M = 100 W, 27.5 s).
    for name, ev, want_m, deg_after in (
            ("cap 100 then NaN", [Event(10, "cap", 100.0), Event(10, "cap", nan)], 100.0, True),
            ("cap NaN then 100", [Event(10, "cap", nan), Event(10, "cap", 100.0)], 100.0, False),
            ("cap 100 then -inf", [Event(10, "cap", 100.0), Event(10, "cap", -inf)], 100.0, True),
            ("cap -inf then 100", [Event(10, "cap", -inf), Event(10, "cap", 100.0)], 100.0, False),
            ("cap 100 then 50", [Event(10, "cap", 100.0), Event(10, "cap", 50.0)], 50.0, False),
            ("cap 50 then 100", [Event(10, "cap", 50.0), Event(10, "cap", 100.0)], 100.0, False),
            ("cap -5 then NaN", [Event(10, "cap", -5.0), Event(10, "cap", nan)], 0.0, True)):
        tr = run([steady(300, 30)], ev, t=DEFAULT, m0=400.0)
        bad = [k for k in range(len(tr.y)) if not (math.isfinite(tr.y[k]) and 0.0 <= tr.y[k] <= tr.m[k] + 1e-9)]
        fault = any(not cap_valid(e.value) for e in ev)
        if (bad or tr.m[10] != want_m or tr.y[10] > want_m + 1e-9 or tr.held[10] != fault
                or any(tr.held[11:]) != deg_after):
            rep.fail(f"same tick, {name}: M {tr.m[10]} (expected {want_m}), y {tr.y[10]:.2f}, out of [0, M] on {bad[:3]},"
                     f" fault at the tick {tr.held[10]} (expected {fault}), after it {any(tr.held[11:])} (expected {deg_after})")
    for name, ev, want_r, deg_after in (
            ("offset 0.5 then NaN", [Event(10, "offset", 0.5), Event(10, "offset", nan)], 150.0, True),
            ("offset NaN then 0.5", [Event(10, "offset", nan), Event(10, "offset", 0.5)], 150.0, False),
            ("offset 0.5 then inf", [Event(10, "offset", 0.5), Event(10, "offset", inf)], 150.0, True)):
        tr = run([steady(300, 30)], ev, t=DEFAULT, m0=400.0)
        if tr.r[10] != want_r or not tr.held[10] or any(tr.held[11:]) != deg_after or not all(map(math.isfinite, tr.y)):
            rep.fail(f"same tick, {name}: line {tr.r[10]} (expected {want_r}), fault {tr.held[10]}, after {any(tr.held[11:])}"
                     f" (expected {deg_after})")
    for name, ev, want_y in (("engage NaN then 150", [Event(10, "engage", nan), Event(10, "engage", 150.0)], 150.0),
                             ("engage 150 then NaN", [Event(10, "engage", 150.0), Event(10, "engage", nan)], 150.0)):
        tr = run([steady(300, 30)], ev, t=DEFAULT, m0=400.0)
        if abs(tr.origin[10] - want_y) > 1e-9 or not tr.held[10] or not all(map(math.isfinite, tr.y)):
            rep.fail(f"same tick, {name}: engaged at {tr.origin[10]} (expected {want_y}), fault {tr.held[10]}")
    # K6: a state that is not a number takes the last command sent: a NaN engagement while riding 200 W holds 200 W.
    tr = run([steady(200, 20)], [Event(10, "engage", nan)], t=DEFAULT)
    if abs(tr.y[10] - tr.y[9]) > 1e-9 or abs(tr.y[9] - 200.0) > 1e-9:
        rep.fail(f"a NaN engagement at 200 W: {tr.y[9]:.2f} -> {tr.y[10]:.2f} W (the last command, 200 W, expected)")
    # K12: X3 with a non-zero curvature at the cut (the command easing into a fall): it settles on the capped line and
    # never undershoots it (check_cap_floor). The falsifier's case and a grid of cap ticks over the fall's onset.
    n12 = curved = 0
    for t12 in (Tuning(50, 4.0, 4.0), DEFAULT, Tuning(20, 2.0, 2.0), Tuning(50, 1.0, 1.0)):
        for kc in range(21, 45):
            free = run([steady(900, 5), steady(300, 40)], t=t12)
            cap = (free.y[kc - 1] + 300.0) / 2 if kc != 36 or t12 != Tuning(50, 4.0, 4.0) else 541.7
            tr = run([steady(900, 5), steady(300, 40)], [Event(kc, "cap", cap)], t=t12)
            r12 = Report()
            check(tr, t12, r12, f"X3 with curvature, cap {cap:.1f} W at tick {kc} {t12}", tr.y[0])
            for f in r12.fails:
                rep.fail(f)
            n12 += 1
            curved += abs(free.a[kc - 1]) > 1e-6
            if min(tr.y[kc:]) < 300.0 - EPS:
                rep.fail(f"X3 with curvature, cap {cap:.1f} W at tick {kc} {t12}: fell to {min(tr.y[kc:]):.2f} W, below the 300 W line")
    if curved < n12 // 3:
        rep.fail(f"X3 with curvature: only {curved} of {n12} cuts had a non-zero curvature (the test misses its case)")
    # The check itself: a command 2 W under the capped line after X3 fails check_cap_floor.
    tr = run([steady(900, 5), steady(300, 40)], [Event(36, "cap", 541.7)], t=Tuning(50, 4.0, 4.0))
    k3 = tr.exc.index("X3")
    tr.y[k3 + 1] = min(tr.r[k3 + 1], tr.m[k3 + 1]) - 2.0
    r13 = Report()
    check(tr, Tuning(50, 4.0, 4.0), r13, "self-test", tr.y[0])
    if not any("below the capped line" in f for f in r13.fails):
        rep.fail("above: check_cap_floor() does not fail a command under the capped line after X3")
    # A353 (f625k, also at 06071c8): a recovery at rest 50 W below a line falling at 4.1 W/s at (50, x4, 1) climbed in
    # pulses under safe braking (6.25 s against D5's 5.29 s); safe braking now meets the line at rest from below.
    t16 = Tuning(50, 4.0, 1.0)
    bl16 = [Block(139, 246.25, 103.6302083333343), Block(46, 103.6302083333343, 56.4322916666661),
            Block(55, 56.4322916666661, 0.0), Block(40, 0.0, 0.0), Block(25, 0.0, 3.359356511097046e-14),
            Block(12, 3.359356511097046e-14, 6.103328415515826e-13), Block(203, 6.103328415515826e-13, 0.0),
            Block(5, 117.14451348958849, 114.46443377265335), Block(3, 114.46443377265335, 112.85638594249403),
            Block(32, 112.85638594249403, 95.70387575411249)]
    ev16 = [Event(86, "skip", 0.0), Event(457, "engage", 105.96781858201494), Event(353, "cap", 616.5980753014405),
            Event(373, "cap", 255.48177242744842), Event(0, "cap", 151.96156776433398), Event(194, "cap", 141.55408506668627),
            Event(484, "cap", 1e-09), Event(101, "cap", 1e-09), Event(102, "cap", 0.0), Event(103, "cap", 0.0),
            Event(104, "cap", 546.3312833820088), Event(105, "cap", -5.0), Event(106, "cap", 0.0), Event(107, "cap", 1e-09),
            Event(108, "cap", 540.7693665647844), Event(109, "cap", 1e-09), Event(110, "cap", 190.28109936183873)]
    tr = run(bl16, ev16 + nan_window(100, 39), t=t16, m0=2000.0)
    r16 = Report()
    check(tr, t16, r16, "A353: recovery under a falling line", tr.y[0])
    for f in r16.fails:
        rep.fail(f)
    land = next((k for k in range(139, len(tr.y)) if abs(tr.y[k] - tr.r[k]) <= EPS), None)
    if r16.recoveries == 0 or land is None or (land - 139) * DT > ramp_bound(t16, tr.r[139] - DT * tr.piece[139][1] - tr.y[138],
                                                                             0.0, 0.0, tr.piece[139][1]):
        rep.fail(f"A353: recovery checked {r16.recoveries}, on the line at tick {land} (D5's ramp_bound from tick 139)")
    # Round 17 (f625l). D5 below a falling line at (50, x1, 1): the meet from below now meets the line one tick of its
    # fall early, so safe braking accepts it on its own terms (7 of 400 recoveries missed D5, worst 1.31x). The
    # falsifier's repro, its second case (s = -3.75 W/s, 52 W below) and a sweep of 360 recoveries, 0 misses.
    t17 = Tuning(50, 1.0, 1.0)
    cases = [("f625l repro", [ramp(1000, 600, 80)], 950.0, 2)]
    misses = n17 = 0
    for s in (-0.5, -1.0, -2.0, -3.75, -5.0, -7.5, -10.0, -15.0, -20.0, -30.0, -40.0, -49.0):
        for d in (5, 10, 20, 30, 40, 52, 70, 100, 150, 200):
            for R in (2, 4, 5):
                cases.append((f"below a {s} W/s line, {d} W, X5 0..{R - 1}",
                              [ramp(1000, 1000 + s * min(80.0, 950 / abs(s)), min(80.0, 950 / abs(s))), steady(1000 + s * min(80.0, 950 / abs(s)), 20)],
                              1000.0 - d, R))
    for name, bl, y0, R in cases:
        tr = run(bl, nan_window(0, R), t=t17, y0=y0, m0=5000.0)
        r17 = Report()
        check(tr, t17, r17, f"D5 below a falling line {t17}: {name}", tr.y[0])
        for f in r17.fails:
            rep.fail(f)
        n17 += 1
        misses += any("recovery" in f for f in r17.fails)
        if name == "f625l repro" and r17.recoveries == 0:
            rep.fail("D5 below a falling line: the f625l repro checks no recovery")
    # K12's pass-through (f625l): a falling command passing within ε of the line, then on through it, is caught over
    # the whole window; the model itself stays on the 300 W line.
    t12b = Tuning(50, 4.0, 4.0)
    tr = run([steady(900, 5), steady(300, 40)], [Event(28, "cap", 358.33)], t=t12b)
    r18 = Report()
    check(tr, t12b, r18, "X3 at 358.33 W, tick 28 (K12's pass-through)", tr.y[0])
    for f in r18.fails:
        rep.fail(f)
    if min(tr.y[28:]) < 300.0 - EPS:
        rep.fail(f"X3 at 358.33 W, tick 28: the command falls to {min(tr.y[28:]):.2f} W under the 300 W line")
    # The check itself, on K12's own trace: an X3 that keeps the negative curvature passes within ε of the line
    # (299.7 W) still falling, then falls through it to 179.2 W; check() must report it (the self-test swaps the
    # cut for K12's for this one run).
    good = Easer._at_cap
    def k12(self, st, m, line):          # _at_cap with K12's change: the curvature kept after the slope is reduced
        floor = min(line, m)
        ok = lambda v, a: profile_extrema(m, v, a, slope_change(v, a, 0.0, self.t))[0] >= floor - 1e-9
        v, a = min(st.v, 0.0), min(st.a, 0.0)
        if ok(v, a):
            return State(m, v, a)
        lo, hi = v, 0.0
        for _ in range(60):
            mid = (lo + hi) / 2
            lo, hi = (lo, mid) if ok(mid, 0.0) else (mid, hi)
        return State(m, hi, a)
    Easer._at_cap = k12
    try:
        tr = run([steady(900, 5), steady(300, 40)], [Event(28, "cap", 358.33)], t=t12b)
    finally:
        Easer._at_cap = good
    passed = any(abs(tr.y[j] - tr.r[j]) <= EPS for j in range(28, len(tr.y)))
    r19 = Report()
    check(tr, t12b, r19, "self-test", tr.y[0])
    if not passed or min(tr.y[28:]) > 300.0 - 10 * EPS:
        rep.fail(f"above: K12's self-test trace does not pass the line and fall through it (min {min(tr.y[28:]):.1f} W)")
    if not any("below the capped line" in f for f in r19.fails):
        rep.fail("above: check_cap_floor() does not catch a fall through the line after a pass within ε of it")
    # An invalid initial cap (f625l L12): a NaN m0 is a fault from the first tick (no cap known), and the command holds.
    tr = run([steady(100, 5), steady(300, 20)], [], t=DEFAULT, m0=nan)
    if not all(tr.held) or max(tr.y) > 100.0 + 1e-9:
        rep.fail(f"a NaN initial cap: held on {sum(tr.held)} of {len(tr.y)} ticks, up to {max(tr.y):.2f} W (expected"
                 " held throughout, holding 100 W)")
    # 4. A cap below 0 W.
    for bl, ev, m0 in (([steady(200, 10), steady(300, 20)], [Event(20, "cap", -5.0)], 2000.0),
                       ([steady(200, 10)], [], -5.0), ([steady(0, 10)], [Event(4, "cap", -1e-6)], 100.0)):
        tr = run(bl, ev, t=DEFAULT, m0=m0)
        r4 = Report()
        check(tr, DEFAULT, r4, f"cap below 0 W: {bl} {ev} m0 {m0}", tr.y[0])
        for f in r4.fails:
            rep.fail(f)
        k0 = ev[0].tick if ev else 0
        if any(y < 0.0 or y > 0.0 for y in tr.y[k0:]):
            rep.fail(f"cap below 0 W: output {min(tr.y[k0:]):g}..{max(tr.y[k0:]):g} W (expected 0 W)")
    # The meet's end: sampled past its duration, the command holds where it met the line, at rest (in the line's frame
    # it falls back at -s), so the state it reports is the state it sent (check_state).
    for t, s in ((DEFAULT, 0.17), (DEFAULT, 8.0), (Tuning(50, 4.0, 1.0), 40.0)):
        ez = Easer(t)
        ez._plan(State(500.0, 0.0, 0.0), 120.0, s, t.r_up, -t.r_dn, None, True)
        ez.meet, ez.meet_fs = True, s
        dur = ez.traj.duration
        p_end, v_end, _ = ez.traj.at_time(dur)
        ez.elapsed = dur + 0.3 * DT
        got = ez._sample(False)
        want = (p_end - s * 0.3 * DT, -s, 0.0)
        if abs(v_end + s) > 1e-6 or any(abs(a - b) > 1e-9 for a, b in zip(got, want)):
            rep.fail(f"meet onto a {s} W/s line {t}: past its end {got}, expected {want} (at rest where it met the"
                     f" line; it ended with relative slope {v_end})")
    # Seed 1 plan 1270 (round 14): a return onto a -5 W/s ramp from 394 W above at the full descent rate after an offset
    # (Ruckig answered it 24 s slow, where ramp_bound allows 18.75 s): P7 on the ramp.
    t = Tuning(30, 1.25, 2.0)
    bl = [Block(8, 211.3162552851174, 155.94678244643234), Block(40, 567.75, 567.75), Block(2, 447.75, 447.75),
          Block(4, 0.0, 0.0), Block(80, 0.0, 389.09222933136766), Block(20, 389.09222933136766, 389.09222933136766),
          Block(1, 484.0704171388558, 485.77284654283574), Block(40, 485.77284654283574, 769.1445526888376),
          Block(20, 829.1445526888376, 829.1445526888376), Block(120, 142.87990757461876, 0.0)]
    ev = [Event(167, "skip", 0.0), Event(195, "offset", 1.05), Event(112, "engage", 65.87145234421628)]
    tr = run(bl, ev, t=t, m0=2000.0)
    r6 = Report()
    check(tr, t, r6, "a return onto a -5 W/s ramp: seed 1 plan 1270", tr.y[0])
    for f in r6.fails:
        rep.fail(f)
    # The check itself: a sent position 0.5 W off the state the easer reports fails check_state.
    tr = run([steady(100, 5), steady(300, 30)])
    tr.y[30] += 0.5
    r7 = Report()
    check(tr, DEFAULT, r7, "self-test", tr.y[0])
    if not any("state not the one sent" in f for f in r7.fails):
        rep.fail("above: check_state() does not fail a sent position off the reported state")
    # 5. The check itself: a held command above a rising line (rounds 1-13's step 5) fails check_above.
    tr = run([steady(300, 5), ramp(300, 350, 300)], [Event(100, "offset", 0.5)])
    for k in range(100, len(tr.y)):
        tr.y[k], tr.v[k], tr.a[k] = tr.y[99], 0.0, 0.0
    r5 = Report()
    check_above(tr, DEFAULT, r5, "self-test")
    if not any("P7 still above the line" in f for f in r5.fails):
        rep.fail("above: check_above() does not fail a command held above a rising line")
    if report:
        print(f"P7 on every line (round 14): the f625i repro, {n} plans over slopes to 0± (P7 checked on {checked}),"
              f" {len(cases)} not-a-number plans (X5, then normal planning), caps below 0 W (output 0 W)")


def main(argv):
    report = "--report" in argv
    n = int(argv[argv.index("--random") + 1]) if "--random" in argv else 2000
    seeds = ([int(x) for x in argv[argv.index("--seeds") + 1].split(",")] if "--seeds" in argv else [585])
    rep = Report()
    if "--golden" in argv:
        tables(rep, report)
        golden(rep, report, emit=True)
        return 0
    # --no-golden: the golden plans are run and checked, their pinned sums not compared (fix round 4: the mutation run
    # shows each rule killed by a property, not only by a pinned trace).
    pins = "--no-golden" not in argv
    sections = [
        lambda: tables(rep, report), lambda: corners(rep, report), lambda: pinned(rep, report),
        lambda: boundary(rep, report), lambda: recovery(rep, report), lambda: persistent_random(rep, report),
        lambda: split_equivalence(rep, report), lambda: constants(rep, report), lambda: line_independence(rep, report),
        lambda: repros(rep, report), lambda: invalid_windows(rep, report), lambda: invalid_falls(rep, report),
        lambda: cap_events(rep, report), lambda: above(rep, report), lambda: fall_lag(rep, report),
        lambda: families(rep, report, 1 if "--families" in argv else FAMILY_STRIDE),
        lambda: golden(rep, report, pins=pins), lambda: ramp_pairs(rep, report),
        lambda: invalid_random(rep, report, int(argv[argv.index("--invalid") + 1]) if "--invalid" in argv else 2000),
        lambda: held(rep, report)] + [lambda seed=seed: randoms(rep, n, report, seed) for seed in seeds]
    for section in sections:
        # A section that raises is a failure, reported as such (fix round 4: a mutant crashed the suite in held()).
        try:
            section()
        except Exception as exc:   # noqa: BLE001 - every exception is a failure of the model
            rep.fail(f"CRASH: {type(exc).__name__}: {exc}")
    if rep.fall_lag < 100:
        rep.fail(f"P10 judged on only {rep.fall_lag} vertices over the suite (the check tests nothing)")
    if report:
        print("Named exceptions (ticks that break the curvature/jerk band): " +
              ", ".join(f"{k} {rep.cuts[k]} ticks, largest slope change {rep.worst.get(k, 0.0):.1f} W/s"
                        for k in ("X2", "X3", "X4")) + f"; X5 (an input not a number) {rep.cuts['X5']} ticks"
              f" ({rep.held_runs} runs checked against the stop, {rep.recoveries} landings after it checked);"
              f" P7 on every line: {rep.above_checked} downward steps checked; P10: {rep.fall_lag} vertices into a fall"
              " checked")
        print(f"P8: {rep.plans} plans, {rep.ff_plans} with every input valid (never held, the status never raised);"
              f" erg_input_invalid raised on {rep.invalid_ticks} ticks, each with an input not a number")
    if rep.fails:
        print("FAIL", rep.nfail, "failures by kind:", rep.kinds)
        for f in rep.fails:
            print("  " + (f if len(f) <= 400 else f[:150] + " … " + f[-240:]))
        return 1
    print("erg_slew (simple easing, closed form): all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
