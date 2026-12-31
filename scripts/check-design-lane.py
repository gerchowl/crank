#!/usr/bin/env python3
"""Check the ride state lane's height arithmetic and cross-references in DESIGN.md (#584).

DESIGN §18.2 sums the lane's rows to the 150 px band, for the coach lane and for a banner, and derives the trace
stack and the metric column's room at 1440x900 and 1024x768 from the main row. This recomputes each sum from the
tables and figures in the text, so a changed row height or budget that no longer adds up fails. It also requires that
#536 and #438 item 3 are marked superseded by #584 and that every amended section names the state lane.
Usage: check-design-lane.py [root]
"""
import re
import sys
from pathlib import Path

root = Path(sys.argv[1] if len(sys.argv) > 1 else ".")
design = (root / "docs/design/DESIGN.md").read_text(encoding="utf-8")
errors = []


def section(title: str, text: str = design) -> str:
    """The body of the `## title` or `### title` section (up to the next heading of the same or a higher level)."""
    m = re.search(rf"^(#{{2,3}}) {re.escape(title)}.*?$", text, re.M)
    if not m:
        errors.append(f"DESIGN.md has no section '{title}'")
        return ""
    rest = text[m.end():]
    end = re.search(rf"^#{{2,{len(m.group(1))}}} ", rest, re.M)
    return rest[: end.start()] if end else rest


s18_2 = section("18.2 Grid")
s18_3 = section("18.3 Ride anatomy")

# Lane table: `| <coach|banner|both> | row | height | rule |`; a "**total**" row carries the stated sum in bold.
rows = {"coach": [], "banner": [], "both": []}
totals = {}
for line in s18_2.splitlines():
    cells = [c.strip() for c in line.strip().strip("|").split("|")]
    if len(cells) != 4 or not line.startswith("|"):
        continue
    kind, _row, height, _rule = cells
    if kind in rows and not height.startswith("**"):
        m = re.fullmatch(r"(?:(\d+) × )?(\d+)(?: = \d+)?", height)
        if not m:
            errors.append(f"lane table: cannot read the height '{height}'")
            continue
        rows[kind].append(int(m.group(1) or 1) * int(m.group(2)))
    m = re.fullmatch(r"\*\*(coach lane|banner)\*\*", kind)
    if m:
        t = re.search(r"\*\*(\d+)\*\*", height)
        if t:
            totals[m.group(1)] = int(t.group(1))
for key, kind in (("coach lane", "coach"), ("banner", "banner")):
    if key not in totals:
        errors.append(f"lane table has no '**{key}**' total row (DESIGN §18.2)")
        continue
    got = sum(rows["both"]) + sum(rows[kind])
    if got != totals[key]:
        errors.append(f"{key}: rows sum to {got} px, the table says {totals[key]} px")
    if totals[key] != 150:
        errors.append(f"{key} totals {totals[key]} px, the band is 150 px")

# Main row, trace stack and the metric column's room.
m = re.search(r"The main row is the inner height less (\d+) px: (\d+) px at 1440×900 and (\d+) px at 1024×768", s18_2)
if not m:
    errors.append("§18.2 no longer states the main row heights")
else:
    main = {1440: int(m.group(2)), 1024: int(m.group(3))}
    for w, h in ((1024, 768), (1440, 900)):
        need = f"**{main[w] - 150} px** at {w}×{h} ({main[w]} − 150)"
        if need not in s18_2:
            errors.append(f"trace stack at {w}: the text must say '{need}'")
    mm = re.search(r"three 1 px dividers and the panel's 2 px border = \*\*(\d+) px\*\*", s18_2)
    band = re.search(r"the minimum then (\d+) px", s18_2)
    t1 = re.search(r"the T1 row (\d+) px", s18_2)
    t2 = re.search(r"three T2 rows of (\d+) px", s18_2)
    if not (mm and band and t1 and t2):
        errors.append("§18.2 no longer states the metric column's minimum")
    else:
        minimum = int(t1.group(1)) + 3 * int(t2.group(1)) + 3 + 2
        if minimum != int(mm.group(1)):
            errors.append(f"metric column minimum: {t1.group(1)} + 3 × {t2.group(1)} + 3 + 2 = {minimum}, text says {mm.group(1)}")
        for w in (1024, 1440):
            plain, with_band = main[w] - int(mm.group(1)), main[w] - int(band.group(1))
            if f"**{plain} px**" not in s18_2 or f"{with_band} px" not in s18_2:
                errors.append(f"§18.2 metric room at {w}: the text must say **{plain} px** ({with_band} px with the band)")

# Supersession and references.
if not re.search(r"~~The coach lane goes in the metric column[^~]*~~ \(#438 item 3[^)]*#536[^)]*\)\s+superseded by #584", s18_2):
    errors.append("§18.2 does not strike the metric-column coach lane placement as #438 item 3 / #536, superseded by #584")
if not re.search(r"~~The coach lane cell goes in the metric column[^~]*~~ \(#438 item 3, #536\) superseded by", s18_3):
    errors.append("§18.3 does not mark #438 item 3 / #536 superseded")
for title in ("5.2 Ride", "6.1 Grid", "16.1 Ride", "17.6 UI", "18.2 Grid", "18.3 Ride anatomy"):
    if "state lane" not in section(title):
        errors.append(f"§{title} does not name the ride state lane (#584)")
for need in ("An ask that arrives while a banner holds", "Rejected alternative", "One banner at a time", "Implementation owes"):
    if need not in s18_3:
        errors.append(f"§18.3 lacks '{need}'")

if errors:
    sys.exit("design-lane: " + "\n  ".join(errors))
print(f"design-lane: ok (coach {totals.get('coach lane')} px, banner {totals.get('banner')} px)")
