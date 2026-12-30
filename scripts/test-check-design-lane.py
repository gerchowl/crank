#!/usr/bin/env python3
"""Regression test for scripts/check-design-lane.py (#584).

The real DESIGN.md must pass; each acceptance item (heights sum to the band at both viewports, the metric budget,
#536 / #438 item 3 superseded, the lane named in every amended section, the held-ask rule) must fail when it is undone.
Usage: test-check-design-lane.py [root [check-design-lane.py]]
"""
import subprocess
import sys
import tempfile
from pathlib import Path

root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
check = Path(sys.argv[2] if len(sys.argv) > 2 else Path(__file__).resolve().parent / "check-design-lane.py").resolve()
design = (root / "docs/design/DESIGN.md").read_text(encoding="utf-8")


def run(text: str) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as d:
        f = Path(d) / "docs/design/DESIGN.md"
        f.parent.mkdir(parents=True)
        f.write_text(text, encoding="utf-8")
        return subprocess.run([sys.executable, "-I", str(check), d], capture_output=True, text=True)


def expect(name: str, text: str, ok: bool, needle: str = "") -> None:
    r = run(text)
    if (r.returncode == 0) != ok or (needle and needle not in r.stdout + r.stderr):
        sys.exit(f"test-check-design-lane: {name}: expected {'pass' if ok else 'fail'} {needle!r}, got {r.returncode}\n{r.stdout}{r.stderr}")


def mutate(old: str, new: str) -> str:
    assert design.count(old) == 1, old
    return design.replace(old, new)


expect("real tree", design, True)
expect("coach row grows by 1 px", mutate("| coach | reason: T3 (line-height 1) | 32 |", "| coach | reason: T3 (line-height 1) | 33 |"), False, "coach lane: rows sum to 151")
expect("banner padding shrinks", mutate("| banner | bottom padding | 4 |", "| banner | bottom padding | 3 |"), False, "banner: rows sum to 149")
expect("band stated wrong", mutate("| **banner** | 2 + 144 + 4 | **150** |", "| **banner** | 2 + 144 + 4 | **148** |"), False, "banner")
expect("metric minimum changes", mutate("= **453 px**", "= **455 px**"), False, "metric column minimum")
expect("trace stack at 1024", mutate("**329 px** at 1024×768 (479 − 150)", "**330 px** at 1024×768 (479 − 150)"), False, "trace stack at 1024")
expect("main row changes", mutate("479 px at 1024×768 (the §6.2", "480 px at 1024×768 (the §6.2"), False, "")
expect("#536 not superseded", mutate("(#438 item 3, 2026-11-03, #536:", "(#438, 2026-11-03:"), False, "")
expect("lane unnamed in §6.1", mutate("**Banners** (the ride state lane, §18.3;", "**Banners** (row 4, §18.3;"), False, "§6.1 Grid")
expect("held-ask rule removed", mutate("**An ask that arrives while a banner holds.**", "**An ask.**"), False, "An ask that arrives while a banner holds")
expect("rejected alternative removed", mutate("**Rejected alternative:**", "**Alternative:**"), False, "Rejected alternative")
print("test-check-design-lane: ok")
