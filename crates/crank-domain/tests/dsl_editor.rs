//! The editor's reading of a text (ADR-0011 §2.3, §2.5; #757): the vocabulary tables agree
//! with the parser, and `parse_dsl_report` places each node's head span.
use crank_domain::workout::{DslReport, NodeSpan, WorkoutNode, parse_dsl, parse_dsl_report, vocab};
use serde_json::Value;
use std::collections::BTreeSet;

const FTP: f64 = 280.0;

fn ids() -> impl FnMut() -> String {
    let mut next = 0;
    move || {
        next += 1;
        format!("n:{next}")
    }
}
fn parses(text: &str) -> bool {
    parse_dsl(text, FTP, &mut ids()).is_ok()
}
/// The text of a UTF-16 span of `text`.
fn utf16_slice(text: &str, span: NodeSpan) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    String::from_utf16(&units[span.offset..span.offset + span.length]).expect("a span on chars")
}
/// The head texts of `text`'s nodes, in pre-order.
fn heads(text: &str) -> Vec<String> {
    match parse_dsl_report(text, FTP, &mut ids()) {
        DslReport::Parsed { spans, .. } => spans.iter().map(|s| utf16_slice(text, *s)).collect(),
        DslReport::Invalid { error, .. } => panic!("{text}: {error}"),
    }
}

/// The parsing golden texts of #68 (`tests/vectors/dsl.json`, the frozen TS parity cases).
fn golden_texts() -> Vec<String> {
    let path = format!("{}/tests/vectors/dsl.json", env!("CARGO_MANIFEST_DIR"));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("vectors"))
        .expect("vectors parse");
    v["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|c| c["output"].get("error").is_none())
        .map(|c| c["input"]["text"].as_str().expect("text").to_owned())
        .collect()
}
/// Texts with the words ADR-0008 (variables, `auto`) and ADR-0010 (ranged repeats) add, which
/// the frozen goldens predate.
const LATER_TEXTS: [&str; 2] = [
    "$thr = 95%\n$on = 4m\n$rest = $on / 2\n$n = 3\n$lo = 3\n$hi = 10\n$hrv = 170\n$p = 5w\n\n\
     8m ramp 45%-auto\n$n x[+$p](\"On\" $on $thr, \"Off\" $rest 50%)\n\
     $lo..$hi x[hr>=$hrv, !last](1m 120%, 1m 50%)\n5m ramp auto-40%",
    "10m 50%\n3..10x[HR>=170, !LAST](1m 120%, 1m 50%)\n4..6X[hr>=165](30s 130%)\n5m RAMP AUTO-40%",
];

/// Every table, as one set of words.
fn vocabulary() -> BTreeSet<&'static str> {
    let mut all = BTreeSet::new();
    all.extend(vocab::END_KEYWORDS);
    all.extend(vocab::END_UNITS);
    all.extend(vocab::TARGET_KEYWORDS);
    all.extend(vocab::TARGET_UNITS.map(|(w, _)| w));
    all.extend(vocab::CADENCE_UNITS);
    all.extend(vocab::RECOVERY_FLAGS.map(|(w, _)| w));
    all.extend(vocab::RAMP_ENDS);
    all.extend(vocab::REPEAT_FLAGS);
    all.extend(vocab::REPEAT_TRIGGERS);
    all.extend(vocab::PROGRESSION_UNITS.map(|(w, _)| w));
    all.extend([vocab::REPEAT_MARK, vocab::RANGE_MARK]);
    all
}

/// The words of `text` outside labels and comments.
fn words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut chars = text.chars();
    let flush = |word: &mut String, out: &mut Vec<String>| {
        if !word.is_empty() {
            out.push(std::mem::take(word));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                flush(&mut word, &mut out);
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '#' => {
                flush(&mut word, &mut out);
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() || "()[],;".contains(c) => flush(&mut word, &mut out),
            c => word.push(c),
        }
    }
    flush(&mut word, &mut out);
    out
}
/// The keyword and unit parts of a word: what is left once its numbers, signs, range dashes
/// and `$names` are taken out (`hr<118` → `hr<`, `1h5m30s` → `h m s`, `$lo..$hi` → nothing).
fn keyword_parts(word: &str) -> Vec<String> {
    let lower = word.to_lowercase();
    let mut kept = String::new();
    let mut chars = lower.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' {
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                chars.next();
            }
            kept.push(' ');
        } else if c.is_ascii_digit() || "+-.".contains(c) {
            kept.push(' ');
        } else {
            kept.push(c);
        }
    }
    kept.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn every_keyword_the_parser_accepts_is_in_a_table() {
    let vocabulary = vocabulary();
    let texts: Vec<String> = golden_texts()
        .into_iter()
        .chain(LATER_TEXTS.map(str::to_owned))
        .collect();
    let mut seen = BTreeSet::new();
    for text in &texts {
        assert!(parses(text), "a golden text parses: {text}");
        for word in words(text) {
            // A declaration's `=` and operators are expression syntax, not vocabulary.
            if ["=", "+", "-", "*", "/"].contains(&word.as_str()) {
                continue;
            }
            for part in keyword_parts(&word) {
                assert!(
                    vocabulary.contains(part.as_str()),
                    "'{part}' (in '{word}' of {text:?}) is accepted by the parser but in no table"
                );
                seen.insert(part);
            }
        }
    }
    // The walk reaches every table, so it is not vacuous.
    for word in [
        "lap", "hr<", "kj", "h", "m", "s", "ramp", "free", "%", "w", "bpm", "rpm",
    ] {
        assert!(seen.contains(word), "the goldens use '{word}'");
    }
    for word in ["!cap", "!coach", "!last", "auto", "hr>=", "x"] {
        assert!(seen.contains(word), "the goldens use '{word}'");
    }
}

/// `entry` of `table`, spelt `written`, in its position, as a whole text.
fn in_position(table: &str, entry: &str, written: &str) -> String {
    match (table, entry) {
        ("END_KEYWORDS", "hr<") => format!("{written}140 2m..4m 50%"),
        ("END_KEYWORDS", _) => format!("{written} 50%"),
        ("END_UNITS", _) => format!("10{written} 50%"),
        ("TARGET_KEYWORDS", "ramp") => format!("5m {written} 50-75%"),
        ("TARGET_KEYWORDS", _) => format!("5m {written}"),
        ("TARGET_UNITS", _) => format!("5m 100{written}"),
        ("CADENCE_UNITS", _) => format!("5m 50% 90{written}"),
        ("RECOVERY_FLAGS", _) => format!("hr<140 2m..4m 50% {written}"),
        ("RAMP_ENDS", _) => format!("5m 50%\n5m ramp {written}-75%\n5m 80%"),
        ("REPEAT_FLAGS", _) => format!("3x[{written}](5m 50%)"),
        ("REPEAT_TRIGGERS", _) => format!("3..10x[{written}170](5m 50%)"),
        ("PROGRESSION_UNITS", _) => format!("3x[+5{written}](5m 50%)"),
        ("REPEAT_MARK", _) => format!("3{written}(5m 50%)"),
        ("RANGE_MARK", _) => format!("3{written}10x[hr>=170](5m 50%)"),
        _ => panic!("no position written for {table}'s '{entry}': add one"),
    }
}

#[test]
fn every_table_entry_parses_in_its_position_in_any_case() {
    let tables: [(&str, Vec<&str>); 13] = [
        ("END_KEYWORDS", vocab::END_KEYWORDS.to_vec()),
        ("END_UNITS", vocab::END_UNITS.to_vec()),
        ("TARGET_KEYWORDS", vocab::TARGET_KEYWORDS.to_vec()),
        (
            "TARGET_UNITS",
            vocab::TARGET_UNITS.iter().map(|(w, _)| *w).collect(),
        ),
        ("CADENCE_UNITS", vocab::CADENCE_UNITS.to_vec()),
        (
            "RECOVERY_FLAGS",
            vocab::RECOVERY_FLAGS.iter().map(|(w, _)| *w).collect(),
        ),
        ("RAMP_ENDS", vocab::RAMP_ENDS.to_vec()),
        ("REPEAT_FLAGS", vocab::REPEAT_FLAGS.to_vec()),
        ("REPEAT_TRIGGERS", vocab::REPEAT_TRIGGERS.to_vec()),
        (
            "PROGRESSION_UNITS",
            vocab::PROGRESSION_UNITS.iter().map(|(w, _)| *w).collect(),
        ),
        ("REPEAT_MARK", vec![vocab::REPEAT_MARK]),
        ("RANGE_MARK", vec![vocab::RANGE_MARK]),
        (
            "DURATION_UNITS",
            vocab::DURATION_UNITS.iter().map(|(u, _)| *u).collect(),
        ),
    ];
    for (table, entries) in &tables {
        for entry in entries {
            // The duration units are the end units' durations, in the order a duration writes them.
            let (table, entry) = if *table == "DURATION_UNITS" {
                assert!(vocab::END_UNITS.contains(entry), "'{entry}' is an end unit");
                ("END_UNITS", *entry)
            } else {
                (*table, *entry)
            };
            assert_eq!(
                entry,
                entry.to_lowercase(),
                "{table} is written in lower case"
            );
            for written in [entry.to_owned(), entry.to_uppercase()] {
                let text = in_position(table, entry, &written);
                assert!(parses(&text), "{table}'s '{written}' parses in {text:?}");
            }
        }
    }
    // Each flag sets its own policy.
    for (word, policy) in vocab::RECOVERY_FLAGS {
        let doc = parse_dsl(&format!("hr<140 2m..4m 50% {word}"), FTP, &mut ids()).unwrap();
        let WorkoutNode::Step(s) = &doc.nodes[0] else {
            panic!("a step")
        };
        assert!(
            matches!(&s.end, crank_domain::workout::StepEnd::HrRecovery { on_unreachable, .. } if *on_unreachable == policy),
            "{word}"
        );
    }
}

/// The tables that carry a meaning are what the parser reads and what the printer writes:
/// each entry parses to its meaning and prints back as its own word.
#[test]
fn each_typed_entry_parses_to_its_meaning_and_prints_as_its_word() {
    use crank_domain::workout::{Num, PowerTarget, StepEnd, Unit, print_dsl};
    use vocab::TargetUnit;
    let round_trip = |text: &str| {
        let doc = parse_dsl(text, FTP, &mut ids()).unwrap();
        assert_eq!(print_dsl(&doc.vars, &doc.nodes), text, "prints back");
        doc
    };
    let mut units = Vec::new();
    for (word, unit) in vocab::TARGET_UNITS {
        assert_eq!(unit.word(), word, "{unit:?}'s word is its table entry");
        units.push(unit);
        let doc = round_trip(&format!("5m 100{word}"));
        let WorkoutNode::Step(s) = &doc.nodes[0] else {
            panic!("a step")
        };
        let read = match s.target {
            PowerTarget::PctFtp { value: Num::Lit(_) } => TargetUnit::Pct,
            PowerTarget::Watts { value: Num::Lit(_) } => TargetUnit::Watts,
            PowerTarget::Hr { .. } => TargetUnit::Bpm,
            ref other => panic!("{word}: {other:?}"),
        };
        assert_eq!(read, unit, "{word}");
    }
    assert_eq!(
        units,
        [TargetUnit::Pct, TargetUnit::Watts, TargetUnit::Bpm],
        "every target unit has an entry"
    );
    for (word, unit) in vocab::PROGRESSION_UNITS {
        let doc = round_trip(&format!("3x[+5{word}](5m 50%)"));
        let WorkoutNode::Repeat(r) = &doc.nodes[0] else {
            panic!("a repeat")
        };
        let p = r.progression.as_ref().expect("a progression");
        let read = match (&p.watts_per_rep, &p.pct_per_rep) {
            (Some(_), None) => Unit::Watts,
            (None, Some(_)) => Unit::Pct,
            other => panic!("{word}: {other:?}"),
        };
        assert_eq!(read, unit, "{word}");
    }
    // Both progressions print in the table's order.
    let (w, p) = (vocab::PROGRESSION_UNITS[0].0, vocab::PROGRESSION_UNITS[1].0);
    round_trip(&format!("3x[+5{w}, -2{p}](5m 50%)"));
    for (word, scale) in vocab::DURATION_UNITS {
        let doc = round_trip(&format!("2{word} 50%"));
        let WorkoutNode::Step(s) = &doc.nodes[0] else {
            panic!("a step")
        };
        assert!(
            matches!(s.end, StepEnd::Time { s: Num::Lit(v) } if v.to_bits() == f64::from(2 * scale).to_bits()),
            "{word}"
        );
    }
    // The seconds unit is the table's one-second entry.
    assert!(vocab::DURATION_UNITS.contains(&(vocab::SECONDS, 1)));
    for (i, (word, _)) in vocab::RECOVERY_FLAGS.iter().enumerate() {
        let text = format!("hr<140 2m..4m 50% {word}");
        let doc = parse_dsl(&text, FTP, &mut ids()).unwrap();
        let printed = print_dsl(&doc.vars, &doc.nodes);
        // The default, the first flag, is not written.
        let expected = if i == 0 {
            "hr<140 2m..4m 50%"
        } else {
            text.as_str()
        };
        assert_eq!(printed, expected, "{word}");
    }
}

#[test]
fn a_steps_span_runs_from_its_end_to_its_last_attribute_without_its_label() {
    assert_eq!(
        heads("\"Warm-up\" 10m ramp 45-70% 90rpm # easy\n\"Rest\"   hr<118   2m..4m 40%  !cap"),
        ["10m ramp 45-70% 90rpm", "hr<118   2m..4m 40%  !cap"]
    );
    assert_eq!(
        heads("lap free; 10kj 52.5-60.5%"),
        ["lap free", "10kj 52.5-60.5%"]
    );
}

#[test]
fn a_repeats_span_is_its_count_and_options_before_its_children() {
    assert_eq!(
        heads("\"Sets\" 3x[+5w, !last](\"On\" 1m 120%, 2x(30s 150%, 30s 50%))"),
        ["3x[+5w, !last]", "1m 120%", "2x", "30s 150%", "30s 50%"]
    );
    assert_eq!(
        heads(
            "$n = 3\n$lo = 3\n$hi = 10\n$hrv = 170\n\n$n x(1m 50%)\n$lo..$hi x[hr>=$hrv, !last](1m 50%)\n\
             3..10x[hr>=170](1m 50%)"
        ),
        [
            "$n x",
            "1m 50%",
            "$lo..$hi x[hr>=$hrv, !last]",
            "1m 50%",
            "3..10x[hr>=170]",
            "1m 50%"
        ]
    );
}

#[test]
fn spans_count_utf16_code_units() {
    // 🚲 is two UTF-16 code units, é one: offsets are the editor's (JavaScript) offsets.
    let text = "\"🚲 Côte\" 3x(\"é\" 1m 120%, 1m 50%)";
    let DslReport::Parsed { spans, .. } = parse_dsl_report(text, FTP, &mut ids()) else {
        panic!("parses")
    };
    assert_eq!(
        spans,
        [
            NodeSpan {
                offset: 10,
                length: 2
            },
            NodeSpan {
                offset: 17,
                length: 7
            },
            NodeSpan {
                offset: 26,
                length: 6
            },
        ]
    );
    assert_eq!(heads(text), ["3x", "1m 120%", "1m 50%"]);
}

#[test]
fn the_report_is_parse_dsl_with_spans() {
    for text in golden_texts() {
        let doc = parse_dsl(&text, FTP, &mut ids()).unwrap();
        let DslReport::Parsed {
            nodes, vars, spans, ..
        } = parse_dsl_report(&text, FTP, &mut ids())
        else {
            panic!("{text} parses")
        };
        assert_eq!((nodes, vars), (doc.nodes.clone(), doc.vars), "{text}");
        assert_eq!(spans.len(), preorder_len(&doc.nodes), "{text}");
    }
    // A text that does not parse reports parse_dsl's first error, as it is.
    for text in [
        "10m 50%; 5q 120%",
        "3..10x(1m 50%)",
        "rmap 50-75%",
        "\"open",
    ] {
        let error = parse_dsl(text, FTP, &mut ids()).unwrap_err();
        let DslReport::Invalid {
            error: reported, ..
        } = parse_dsl_report(text, FTP, &mut ids())
        else {
            panic!("{text} does not parse")
        };
        assert_eq!(reported, error, "{text}");
    }
}

fn preorder_len(nodes: &[WorkoutNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            WorkoutNode::Step(_) => 1,
            WorkoutNode::Repeat(r) => 1 + preorder_len(&r.children),
        })
        .sum()
}
