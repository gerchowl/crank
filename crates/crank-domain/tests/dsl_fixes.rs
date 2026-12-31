//! "Did you mean" and checked fixes (ADR-0011 §2.5, §5; #757): the typo corpus, the fix
//! property, the 64 KiB cut-off and the unused-variable hint.
use crank_domain::workout::{
    DslEdit, DslFix, DslHintKind, DslReport, MAX_FIX_TEXT, parse_dsl, parse_dsl_report, vocab,
};
use proptest::prelude::*;
use serde_json::Value;

const FTP: f64 = 280.0;

fn ids() -> impl FnMut() -> String {
    let mut next = 0;
    move || {
        next += 1;
        format!("n:{next}")
    }
}
fn report(text: &str) -> DslReport {
    parse_dsl_report(text, FTP, &mut ids())
}
/// The fixes of a text that does not parse.
fn fixes(text: &str) -> Vec<DslFix> {
    match report(text) {
        DslReport::Invalid { fixes, .. } => fixes,
        DslReport::Parsed { .. } => panic!("{text:?} parses"),
    }
}
/// `text` with UTF-16 `edits` applied last to first, as ADR-0011 §2.3 says the core does.
fn applied(text: &str, edits: &[DslEdit]) -> String {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    for e in edits.iter().rev() {
        units.splice(e.offset..e.offset + e.length, e.insert.encode_utf16());
    }
    String::from_utf16(&units).expect("edits on chars")
}
/// Every fix's edits are sorted, do not touch, give its text, and that text parses to its tree.
fn assert_checked(text: &str, fix: &DslFix) {
    for w in fix.edits.windows(2) {
        assert!(w[0].offset + w[0].length < w[1].offset, "{text:?}: {w:?}");
    }
    assert_eq!(applied(text, &fix.edits), fix.result.text, "{text:?}");
    let doc = parse_dsl(&fix.result.text, FTP, &mut ids()).expect("the fixed text parses");
    assert_eq!(doc.vars, fix.result.vars);
    assert_eq!(fix.result.spans.len(), count(&doc.nodes));
    assert!(
        fix.result.hints.iter().all(|h| h.fixes.is_empty()),
        "one level"
    );
}
fn count(nodes: &[crank_domain::workout::WorkoutNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            crank_domain::workout::WorkoutNode::Step(_) => 1,
            crank_domain::workout::WorkoutNode::Repeat(r) => 1 + count(&r.children),
        })
        .sum()
}

fn corpus() -> Value {
    let path = format!(
        "{}/tests/fixtures/dsl_typos.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("corpus")).expect("corpus parses")
}

#[test]
fn the_typo_corpus_gets_its_fixes_and_only_those() {
    let corpus = corpus();
    for case in corpus["cases"].as_array().expect("cases") {
        let text = case["text"].as_str().expect("text");
        let want: Vec<(String, String)> = case["fixes"]
            .as_array()
            .expect("fixes")
            .iter()
            .map(|f| (f[0].as_str().unwrap().into(), f[1].as_str().unwrap().into()))
            .collect();
        let got = fixes(text);
        for f in &got {
            assert_checked(text, f);
        }
        let got: Vec<(String, String)> =
            got.into_iter().map(|f| (f.label, f.result.text)).collect();
        assert_eq!(got, want, "{text:?}");
    }
    for text in corpus["valid"].as_array().expect("valid") {
        let text = text.as_str().expect("text");
        assert!(matches!(report(text), DslReport::Parsed { .. }), "{text}");
    }
}

/// The edit distance ADR-0011 §2.5 suggests by, to tell a far typo from a near one.
fn far_from_every(word: &str, candidates: &[&str]) -> bool {
    let limit = word.chars().count().max(3) / 3;
    candidates
        .iter()
        .all(|c| strsim::osa_distance(&word.to_ascii_lowercase(), c) > limit)
}

/// Items with a keyword or a unit to misspell: (text before the word, the word, text after).
const ITEMS: [(&str, &str, &str); 10] = [
    ("5m ", "ramp", " 50-75%"),
    ("10m ", "free", ""),
    ("", "lap", " 50%"),
    ("hr<140 2m..4m 50% ", "!coach", ""),
    ("hr<140 2m..4m 50% ", "!lower", ""),
    ("5m 50% 90", "rpm", ""),
    ("5m 140", "bpm", ""),
    ("3x[", "!last", "](1m 120%, 1m 50%)"),
    ("10", "kj", " 200w"),
    ("3..10x[", "hr>=", "170](1m 120%, 1m 50%)"),
];

/// A swap of two neighbours, a dropped letter or a doubled one, at `at`.
fn typo(word: &str, kind: u8, at: usize) -> String {
    let mut c: Vec<char> = word.chars().collect();
    let at = at % c.len();
    match kind % 3 {
        0 if c.len() > 1 => {
            let i = at.min(c.len() - 2);
            c.swap(i, i + 1);
        }
        1 if c.len() > 2 => {
            c.remove(at);
        }
        _ => c.insert(at, c[at]),
    }
    c.into_iter().collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    /// ADR-0011 §5: every offered fix is checked (its edits give its text, which parses), and no
    /// fix is offered for a word farther than the threshold from every candidate.
    #[test]
    fn every_offered_fix_parses_and_far_words_get_none(
        picks in prop::collection::vec(0..ITEMS.len(), 1..6),
        which in any::<prop::sample::Index>(),
        kind in 0u8..3,
        at in 0usize..8,
    ) {
        let target = which.index(picks.len());
        let mut text = String::new();
        let mut typed = String::new();
        for (k, &i) in picks.iter().enumerate() {
            let (before, word, after) = ITEMS[i];
            let word = if k == target {
                typed = typo(word, kind, at);
                typed.clone()
            } else {
                word.to_owned()
            };
            if k > 0 {
                text.push('\n');
            }
            text.push_str(before);
            text.push_str(&word);
            text.push_str(after);
        }
        let DslReport::Invalid { fixes, .. } = report(&text) else {
            // A typo can make another valid word (`free` → `fre` is not, but `!lower` → `!lowre`
            // is refused); one that still parses has nothing to fix.
            return Ok(());
        };
        for f in &fixes {
            assert_checked(&text, f);
        }
        let all: Vec<&str> = vocab::END_KEYWORDS
            .into_iter()
            .chain(vocab::TARGET_KEYWORDS)
            .chain(vocab::RECOVERY_FLAGS.map(|(w, _)| w))
            .chain(vocab::REPEAT_FLAGS)
            .chain(vocab::REPEAT_TRIGGERS)
            .chain(vocab::TARGET_UNITS.map(|(w, _)| w))
            .chain(vocab::CADENCE_UNITS)
            .chain(vocab::END_UNITS)
            .collect();
        if far_from_every(&typed, &all) {
            prop_assert!(fixes.is_empty(), "{text:?}: {fixes:?}");
        }
    }
}

/// A valid workout text of at least `min_bytes`.
fn long_text(min_bytes: usize) -> String {
    let mut text = String::new();
    while text.len() < min_bytes {
        text.push_str("5m 50%\n");
    }
    text
}

#[test]
fn fixes_stop_past_64_kib() {
    // A text of exactly 64 KiB that does not parse gets its fixes; one byte more gets none.
    let tail = "5m rmap 50-75%";
    let mut text = long_text(MAX_FIX_TEXT - tail.len() - 8);
    while text.len() + tail.len() < MAX_FIX_TEXT {
        text.push(' ');
    }
    text.push_str(tail);
    assert_eq!(text.len(), MAX_FIX_TEXT);
    let at = fixes(&text);
    assert_eq!(at.len(), 1);
    assert!(at[0].result.text.ends_with("5m ramp 50-75%"));
    let over = format!(" {text}");
    let DslReport::Invalid { error, fixes } = report(&over) else {
        panic!("does not parse")
    };
    assert_eq!(error.message, "Unknown token 'rmap'");
    assert!(fixes.is_empty());
    // Hints past it are listed without their fix, and say so.
    let hinted = format!("$x = 5m\n\n{}", long_text(MAX_FIX_TEXT));
    let DslReport::Parsed { hints, .. } = report(&hinted) else {
        panic!("parses")
    };
    assert_eq!(hints.len(), 1);
    assert!(hints[0].fixes.is_empty());
    assert!(
        hints[0].message.contains("over 64 KiB"),
        "{}",
        hints[0].message
    );
}

fn hints(text: &str) -> Vec<crank_domain::workout::DslHint> {
    match report(text) {
        DslReport::Parsed { hints, .. } => hints,
        DslReport::Invalid { error, .. } => panic!("{text}: {error}"),
    }
}

#[test]
fn an_unused_variable_is_a_hint_with_a_checked_remove_fix() {
    let text = "$on = 4m\n$x = 95% # spare\n$rest = $on / 2\n\n$on 120%, $rest 50%";
    let h = hints(text);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].kind, DslHintKind::UnusedVariable);
    assert_eq!(h[0].message, "$x is declared but not used");
    let units: Vec<u16> = text.encode_utf16().collect();
    assert_eq!(
        String::from_utf16(&units[h[0].offset..h[0].offset + h[0].length]).unwrap(),
        "$x"
    );
    let [fix] = h[0].fixes.as_slice() else {
        panic!("one fix")
    };
    assert_checked(text, fix);
    assert_eq!(fix.label, "Remove $x");
    assert_eq!(
        fix.result.text,
        "$on = 4m\n$rest = $on / 2\n\n$on 120%, $rest 50%"
    );
    assert!(fix.result.hints.is_empty());
    // A used variable, and a text without declarations, have none.
    assert!(hints("$on = 4m\n\n$on 50%").is_empty());
    assert!(hints("5m 50%").is_empty());
}

/// ADR-0011 §2.8 and the ruling of 2027-01-01: a variable used only by an unused declaration
/// is unused too, hinted on each; removing it removes the unused declarations that depend on
/// it, so the result parses.
#[test]
fn chained_unused_variables_are_hinted_on_each_and_removing_one_keeps_the_text_parsing() {
    let text = "$b = 2m\n$a = $b * 2; $c = 3\n$d = $a + 1m\n\n$c x(5m 50%)";
    let h = hints(text);
    let names: Vec<&str> = h
        .iter()
        .map(|h| h.message.split(' ').next().unwrap())
        .collect();
    assert_eq!(names, ["$b", "$a", "$d"]);
    let results: Vec<(&str, &str)> = h
        .iter()
        .map(|h| {
            let [fix] = h.fixes.as_slice() else {
                panic!("{}: one fix", h.message)
            };
            assert_checked(text, fix);
            (fix.label.as_str(), fix.result.text.as_str())
        })
        .collect();
    assert_eq!(
        results,
        [
            ("Remove $b, $a, $d", "$c = 3\n\n$c x(5m 50%)"),
            ("Remove $a, $d", "$b = 2m\n$c = 3\n\n$c x(5m 50%)"),
            ("Remove $d", "$b = 2m\n$a = $b * 2; $c = 3\n\n$c x(5m 50%)"),
        ]
    );
    // The result's own hints have no fix: one level.
    assert_eq!(h[2].fixes[0].result.hints.len(), 2);
    assert!(
        h[2].fixes[0]
            .result
            .hints
            .iter()
            .all(|h| h.fixes.is_empty())
    );
}

/// Hints past the cap of Remove fixes are listed without one and say so.
#[test]
fn hints_past_the_cap_have_no_fix_and_say_so() {
    let text = "$a = 1m\n$b = 2m\n$c = 3m\n$d = 4m\n\n5m 50%";
    let h = hints(text);
    assert_eq!(
        h.iter().map(|h| h.fixes.len()).collect::<Vec<_>>(),
        [1, 1, 1, 0]
    );
    assert_eq!(
        h[3].message,
        "$d is declared but not used; no Remove fix: it is offered for the first 3 unused variables only"
    );
}
