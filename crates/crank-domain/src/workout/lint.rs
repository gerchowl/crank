//! What the workout text editor shows about a text, from the parser's own answer (ADR-0011
//! §2.3, §2.5, §2.8): the head span of each node, checked "did you mean" fixes for the first
//! error, and the unused-variable hint with its checked Remove fix.
use super::dsl::{SpannedDoc, lex, parse_with_spans, vocab};
use super::vars::{expr_refs, node_refs};
use super::{DslError, DslErrorKind, VarDecl, WorkoutNode};
use serde::Serialize;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use strsim::osa_distance;

/// The longest text, in UTF-8 bytes, whose answer carries fixes (ADR-0011 §2.6): a longer
/// text that does not parse gets the parser's message and no fix, and a longer text that
/// parses gets its hints without fixes, so no fixed tree is serialised past it.
pub const MAX_FIX_TEXT: usize = 64 * 1024;
/// The most check parses an answer for a text that does not parse runs (ADR-0011 §2.5,
/// §2.6): each candidate fix is parsed whole before it is offered.
pub const MAX_FIX_CHECKS: usize = 3;
/// The most Remove fixes an answer for a text that parses offers, each checked by one parse
/// (ADR-0011 §2.6, ruling of 2027-01-01). The same 3 as [`MAX_FIX_CHECKS`]: an answer costs at
/// most one parse plus three check parses whether the text parses or not, which is what §2.6's
/// per-keystroke budget was sized on. Unused variables beyond it are hinted without a fix,
/// and their message says so.
pub const MAX_HINT_FIXES: usize = 3;

/// The UTF-16 span of a node's head in the text it was parsed from: a step from its end token
/// to its last attribute (its label excluded); a repeat its count and options (`3x[+5w]`,
/// `$n x`, `3..10x[hr>=170, !last]`, `$lo..$hi x[hr>=$hrv]`), not its body (ADR-0011 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct NodeSpan {
    /// UTF-16 offset of the head's first character, as in JavaScript strings.
    pub offset: usize,
    /// Its UTF-16 length.
    pub length: usize,
}

/// A replacement of a UTF-16 span of the text (length 0 = insertion), in the coordinates of
/// the text as parsed, before any edit of its fix is applied (ADR-0011 §2.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DslEdit {
    /// UTF-16 offset of the replaced span.
    pub offset: usize,
    /// Its UTF-16 length.
    pub length: usize,
    /// The text put in its place; empty deletes the span.
    pub insert: String,
}

/// A fix the core has checked (ADR-0011 §2.3, §2.5): its `edits` applied to the text give
/// `result.text`, which parses whole, and `result` is that parse, so the editor commits it
/// without parsing again. `edits` are sorted by offset and never overlap or touch, all in the
/// original text's coordinates (the semantics of `CodeMirror`'s `ChangeSpec[]`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DslFix {
    /// What the fix writes, for "Did you mean ramp?" (`ramp`, `hr>=170`, `5x`), or for a
    /// hint's fix what it removes (`Remove $b, $a`).
    pub label: String,
    /// The edits, sorted, neither overlapping nor touching.
    pub edits: Vec<DslEdit>,
    /// The parse of the fixed text.
    pub result: FixedText,
}

/// The fixed text of a [`DslFix`] and its parse (ADR-0011 §2.3).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FixedText {
    /// The text with the fix's edits applied.
    pub text: String,
    /// Its workout tree, with ids from the caller's id source.
    pub nodes: Vec<WorkoutNode>,
    /// Its declarations, in order (ADR-0008 §2.6).
    pub vars: Vec<VarDecl>,
    /// The head span of each node, in pre-order of `nodes`.
    pub spans: Vec<NodeSpan>,
    /// Its hints, each with no fix: a fix's result is one level deep (ruling of 2027-01-01).
    pub hints: Vec<DslHint>,
}

/// What a hint is about (ADR-0011 §2.8: the only lint beyond errors).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DslHintKind {
    /// A declaration no block uses, directly or through a used declaration (ADR-0008 §2.6).
    UnusedVariable,
}

/// A hint on a text that parses: never an error, never blocking a save (ADR-0011 §2.8).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DslHint {
    /// What it is about.
    pub kind: DslHintKind,
    /// Display text: "$x is declared but not used", and why there is no fix when it has none
    /// in an answer that offers fixes.
    pub message: String,
    /// UTF-16 offset of the declaration's `$name`.
    pub offset: usize,
    /// Its UTF-16 length.
    pub length: usize,
    /// The checked Remove fix (at most one), or none: past [`MAX_HINT_FIXES`], past
    /// [`MAX_FIX_TEXT`], or inside a [`FixedText`].
    pub fixes: Vec<DslFix>,
}

/// The editor's reading of a text (ADR-0011 §2.3): the parse with the spans of its nodes and
/// its hints, or the first error (§2.4: the parser stays fail-fast) with its checked fixes.
/// Serialised as the boundary's `DslParse` is (`outcome` tag), for measuring the answer's size
/// and cost (`examples/dsl_editor_bench.rs`); the boundary's own type is `crank-core`'s.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DslReport {
    /// The text parses.
    Parsed {
        /// The workout tree, as [`super::parse_dsl`] gives it.
        nodes: Vec<WorkoutNode>,
        /// The declarations, in order (ADR-0008 §2.6).
        vars: Vec<VarDecl>,
        /// The head span of each node, in pre-order of `nodes` (one per node).
        spans: Vec<NodeSpan>,
        /// One unused-variable hint per unused declaration, in declaration order.
        hints: Vec<DslHint>,
    },
    /// The text does not parse.
    Invalid {
        /// The first error in the text, as [`super::parse_dsl`] reports it.
        error: DslError,
        /// The fixes of that error whose whole fixed text parses (ADR-0011 §2.5), at most
        /// [`MAX_FIX_CHECKS`]; none for a text longer than [`MAX_FIX_TEXT`].
        fixes: Vec<DslFix>,
    },
}

/// Parse `text` for the editor: [`super::parse_dsl`]'s answer, with ids from `ids` and the
/// implausible-power check at `ftp`, plus the head span of every node, the hints and the
/// checked fixes (ADR-0011 §2.3, §2.5, §2.8). Check parses take their ids from `ids` too, so a
/// fix's tree can be committed as it is.
#[must_use]
pub fn parse_dsl_report(text: &str, ftp: f64, ids: &mut impl FnMut() -> String) -> DslReport {
    report(text, ftp, ids).0
}

/// [`parse_dsl_report`] with the number of check parses it ran.
pub(crate) fn report(text: &str, ftp: f64, ids: &mut impl FnMut() -> String) -> (DslReport, usize) {
    let parsed = parse_with_spans(text, Some(ftp), ids);
    let mut checker = Checker {
        text,
        ftp,
        ids,
        checks: 0,
    };
    let fixable = text.len() <= MAX_FIX_TEXT;
    let report = match parsed {
        Ok(p) => {
            let hints = hints(text, &p, Some((&mut checker, fixable)));
            DslReport::Parsed {
                nodes: p.doc.nodes,
                vars: p.doc.vars,
                spans: p.spans,
                hints,
            }
        }
        Err(error) => {
            let mut fixes = Vec::new();
            if fixable {
                for (label, edits) in candidates(text, &error) {
                    if checker.checks == MAX_FIX_CHECKS {
                        break;
                    }
                    fixes.extend(checker.check(label, edits));
                }
            }
            DslReport::Invalid { error, fixes }
        }
    };
    (report, checker.checks)
}

/// The head spans of `text`'s nodes, in pre-order, as [`parse_dsl_report`] gives them, for a
/// text printed from a stored tree (`print_dsl`), whose spans `workout_get` answers beside it
/// (ADR-0011 §2.3). A node's position does not depend on the FTP, so the text is read without
/// the implausible-power check: a stored tree is not refused here for a target the athlete's
/// FTP has since made implausible (the editor's own parse at that FTP still reports it).
///
/// # Errors
/// The first error of a text that is not a workout at any FTP. A printed tree does not always
/// read back: one that is DSL-representable does (docs/DSL.md, "Canonical printing"), but a
/// tree that is not (a 0.4 s step prints `0s`, which does not parse) gets its error here.
/// `workout_get` answers that tree with no spans and a WARN log rather than failing the load
/// (crank-core's library.rs `Library::detail`).
pub fn node_spans(text: &str) -> Result<Vec<NodeSpan>, DslError> {
    parse_with_spans(text, None, &mut String::new).map(|p| p.spans)
}

/// Checks candidate fixes against the text they fix, counting its parses.
struct Checker<'a, F: FnMut() -> String> {
    text: &'a str,
    ftp: f64,
    ids: &'a mut F,
    checks: usize,
}
impl<F: FnMut() -> String> Checker<'_, F> {
    /// The fix `edits` make, if the whole text they produce parses (one check parse).
    fn check(&mut self, label: String, edits: Vec<DslEdit>) -> Option<DslFix> {
        let edits = merged(edits)?;
        let text = apply(self.text, &edits)?;
        if text == self.text {
            return None;
        }
        self.checks += 1;
        let p = parse_with_spans(&text, Some(self.ftp), &mut *self.ids).ok()?;
        let hints = hints::<F>(&text, &p, None);
        Some(DslFix {
            label,
            edits,
            result: FixedText {
                text,
                nodes: p.doc.nodes,
                vars: p.doc.vars,
                spans: p.spans,
                hints,
            },
        })
    }
}

/// `edits` sorted, with touching ones joined into one; `None` if two overlap.
fn merged(mut edits: Vec<DslEdit>) -> Option<Vec<DslEdit>> {
    edits.sort_by_key(|e| e.offset);
    let mut out: Vec<DslEdit> = Vec::with_capacity(edits.len());
    for e in edits {
        if let Some(last) = out.last_mut() {
            let end = last.offset + last.length;
            if e.offset < end {
                return None;
            }
            if e.offset == end {
                last.length += e.length;
                last.insert.push_str(&e.insert);
                continue;
            }
        }
        out.push(e);
    }
    Some(out)
}

/// The byte index of UTF-16 offset `at` in `text`; `None` past the end or inside a character.
fn byte_at(text: &str, at: usize) -> Option<usize> {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        if units == at {
            return Some(i);
        }
        if units > at {
            return None;
        }
        units += c.len_utf16();
    }
    (units == at).then_some(text.len())
}

/// The text of the UTF-16 span `offset..offset + length` of `text`.
fn slice(text: &str, offset: usize, length: usize) -> Option<&str> {
    text.get(byte_at(text, offset)?..byte_at(text, offset + length)?)
}

/// `text` with sorted, disjoint `edits` applied (all in `text`'s coordinates).
fn apply(text: &str, edits: &[DslEdit]) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for e in edits {
        let from = byte_at(text, e.offset)?;
        let to = byte_at(text, e.offset + e.length)?;
        out.push_str(text.get(at..from)?);
        out.push_str(&e.insert);
        at = to;
    }
    out.push_str(text.get(at..)?);
    Some(out)
}

/// The unused-variable hints of a parsed text (ADR-0011 §2.8), with a checked Remove fix each
/// while `checker` is given, the text is `fixable` and fewer than [`MAX_HINT_FIXES`] were
/// offered. A variable used only by unused declarations is unused too, hinted on each.
fn hints<F: FnMut() -> String>(
    text: &str,
    p: &SpannedDoc,
    mut checker: Option<(&mut Checker<'_, F>, bool)>,
) -> Vec<DslHint> {
    let vars = &p.doc.vars;
    // A declaration only uses those above it, so one pass from the bottom finds every use.
    let mut used = node_refs(&p.doc.nodes);
    for d in vars.iter().rev() {
        if used.contains(&d.name) {
            expr_refs(&d.expr, &mut used);
        }
    }
    let refs: Vec<BTreeSet<String>> = vars
        .iter()
        .map(|d| {
            let mut r = BTreeSet::new();
            expr_refs(&d.expr, &mut r);
            r
        })
        .collect();
    let mut out = Vec::new();
    let mut offered = 0;
    for (i, (d, at)) in vars.iter().zip(&p.decls).enumerate() {
        if used.contains(&d.name) {
            continue;
        }
        let mut message = format!("${} is declared but not used", d.name);
        let mut fixes = Vec::new();
        match checker.as_mut() {
            None => {}
            Some((_, false)) => {
                let _ = write!(
                    message,
                    "; no Remove fix: the text is over {} KiB",
                    MAX_FIX_TEXT / 1024
                );
            }
            Some(_) if offered == MAX_HINT_FIXES => {
                let _ = write!(
                    message,
                    "; no Remove fix: it is offered for the first {MAX_HINT_FIXES} unused variables only"
                );
            }
            Some((c, true)) => {
                offered += 1;
                // Removing it removes every unused declaration that depends on it, so the
                // result parses (ruling of 2027-01-01).
                let mut gone = BTreeSet::from([d.name.clone()]);
                let mut lines = vec![i];
                for (j, e) in vars.iter().enumerate().skip(i + 1) {
                    if !used.contains(&e.name) && !refs[j].is_disjoint(&gone) {
                        gone.insert(e.name.clone());
                        lines.push(j);
                    }
                }
                let label = format!(
                    "Remove {}",
                    lines
                        .iter()
                        .map(|&j| format!("${}", vars[j].name))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let edits = lines
                    .iter()
                    .map(|&j| {
                        let line = p.decls[j].line;
                        DslEdit {
                            offset: line.offset,
                            length: removed_length(text, line),
                            insert: String::new(),
                        }
                    })
                    .collect();
                fixes.extend(c.check(label, edits));
            }
        }
        out.push(DslHint {
            kind: DslHintKind::UnusedVariable,
            message,
            offset: at.name.offset,
            length: at.name.length,
            fixes,
        });
    }
    out
}

/// The UTF-16 length a declaration's removal deletes: its `line`, and when that ends at a `,`
/// or `;` rather than a newline, the spaces after it, so the next declaration keeps its place.
fn removed_length(text: &str, line: NodeSpan) -> usize {
    let end = line.offset + line.length;
    let Some(from) = byte_at(text, end) else {
        return line.length;
    };
    if text[..from].ends_with('\n') {
        return line.length;
    }
    line.length
        + text[from..]
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .count()
}

/// Where a misspelt word stands, which decides the words it may have meant (ADR-0011 §2.5).
#[derive(Clone, Copy)]
enum Position {
    /// A step's end.
    End,
    /// A step's attribute: its target, cadence or recovery flag.
    Attribute,
    /// A repeat's option.
    Option,
}
/// Whether a vocabulary entry is a prefix that takes a number (`hr<140`, `hr>=170`).
fn takes_number(k: &str) -> bool {
    k.ends_with(['<', '>', '='])
}
impl Position {
    /// The whole words of this position.
    fn keywords(self) -> Vec<&'static str> {
        match self {
            Self::End => vocab::END_KEYWORDS
                .into_iter()
                .filter(|k| !takes_number(k))
                .collect(),
            Self::Attribute => vocab::TARGET_KEYWORDS
                .into_iter()
                .chain(vocab::RECOVERY_FLAGS.map(|(w, _)| w))
                .collect(),
            Self::Option => vocab::REPEAT_FLAGS.to_vec(),
        }
    }
    /// The prefixes before a number of this position.
    fn comparisons(self) -> Vec<&'static str> {
        match self {
            Self::End => vocab::END_KEYWORDS
                .into_iter()
                .filter(|k| takes_number(k))
                .collect(),
            Self::Attribute => Vec::new(),
            Self::Option => vocab::REPEAT_TRIGGERS.to_vec(),
        }
    }
    /// The units after a number of this position.
    fn units(self) -> Vec<&'static str> {
        match self {
            Self::End => vocab::END_UNITS
                .into_iter()
                .chain([vocab::REPEAT_MARK])
                .collect(),
            Self::Attribute => vocab::TARGET_UNITS
                .map(|(w, _)| w)
                .into_iter()
                .chain(vocab::CADENCE_UNITS)
                .collect(),
            Self::Option => vocab::PROGRESSION_UNITS.map(|(w, _)| w).to_vec(),
        }
    }
}

/// The candidates nearest `typed`: at most ⌊max(n, 3) / 3⌋ edits away (n its length in
/// characters, rustc's `find_best_match_for_name` limit), none closer, at most 3, in table
/// order (ADR-0011 §2.5). An exact match is no suggestion.
fn nearest<'c>(typed: &str, candidates: &[&'c str]) -> Vec<&'c str> {
    let limit = typed.chars().count().max(3) / 3;
    let scored: Vec<(usize, &str)> = candidates
        .iter()
        .map(|c| (osa_distance(typed, c), *c))
        .filter(|(d, _)| (1..=limit).contains(d))
        .collect();
    let Some(best) = scored.iter().map(|(d, _)| *d).min() else {
        return Vec::new();
    };
    scored
        .into_iter()
        .filter(|(d, _)| *d == best)
        .map(|(_, c)| c)
        .take(3)
        .collect()
}

/// The words `word` at `pos` may have meant, lower case, nearest first (ADR-0011 §2.5): a
/// number's unit when it starts with a digit or a sign (`95%%`, only for a unit of 2 or more
/// characters), a comparison prefix when it is letters, a comparison and a number (`hr=>170`),
/// else a keyword.
fn suggest(word: &str, pos: Position) -> Vec<String> {
    let lower = word.to_ascii_lowercase();
    if lower.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-')) {
        let cut = lower
            .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
            .unwrap_or(lower.len());
        let (number, unit) = lower.split_at(cut);
        if unit.chars().count() < 2 || unit.contains(|c: char| c.is_ascii_digit()) {
            return Vec::new();
        }
        return nearest(unit, &pos.units())
            .into_iter()
            .map(|u| format!("{number}{u}"))
            .collect();
    }
    if let Some(cut) = comparison(&lower) {
        return nearest(&lower[..cut], &pos.comparisons())
            .into_iter()
            .map(|k| format!("{k}{}", &word[cut..]))
            .collect();
    }
    nearest(&lower, &pos.keywords())
        .into_iter()
        .map(String::from)
        .collect()
}

/// For a word of letters, a comparison and a number or variable (`hr=>170`, `hr>$v`), the
/// byte where the number starts.
fn comparison(lower: &str) -> Option<usize> {
    let is_cmp = |c: char| matches!(c, '<' | '>' | '=');
    let from = lower.find(is_cmp)?;
    let to = from + lower[from..].find(|c: char| !is_cmp(c))?;
    let letters = &lower[..from];
    (!letters.is_empty()
        && letters.chars().all(|c| c.is_ascii_alphabetic())
        && lower[to..].starts_with(|c: char| c.is_ascii_digit() || c == '$'))
    .then_some(to)
}

/// A candidate fix: its label and its edits.
type Candidate = (String, Vec<DslEdit>);

/// The candidate fixes of `e` in `text`, before checking (ADR-0011 §2.5 "Which errors get a
/// fix"); errors whose intent is not in the text get none.
fn candidates(text: &str, e: &DslError) -> Vec<Candidate> {
    let Some(word) = slice(text, e.offset, e.length) else {
        return Vec::new();
    };
    let replace = |new: String| {
        (
            new.clone(),
            vec![DslEdit {
                offset: e.offset,
                length: e.length,
                insert: new,
            }],
        )
    };
    let words = match &e.kind {
        DslErrorKind::UnknownToken => suggest(word, Position::Attribute),
        DslErrorKind::InvalidStepEnd => suggest(word, Position::End),
        DslErrorKind::UnknownRepeatOption => suggest(word, Position::Option),
        DslErrorKind::ReversedPowerRange => return reversed_range(word, e),
        DslErrorKind::InvalidRepRange { min, max } if min.total_cmp(max).is_eq() => {
            return fixed_count(text, e, word, *max).into_iter().collect();
        }
        DslErrorKind::UnknownVariable => variables(text, e, word),
        DslErrorKind::MissingRampRange => ramp_ends(word),
        DslErrorKind::UnspacedEquals => spaced_equals(word).into_iter().collect(),
        DslErrorKind::UnspacedOperator => spaced_operators(word).into_iter().collect(),
        DslErrorKind::MissingPercent => percent_on_numbers(word).into_iter().collect(),
        DslErrorKind::RedundantPercent => one_percent(word).into_iter().collect(),
        _ => Vec::new(),
    };
    words.into_iter().map(replace).collect()
}

/// `75-50%`: the descending ramp the message names, or the range swapped.
fn reversed_range(word: &str, e: &DslError) -> Vec<Candidate> {
    let Some((lo, hi)) = word
        .strip_suffix(vocab::PCT)
        .and_then(|w| w.split_once('-'))
    else {
        return Vec::new();
    };
    let ramp = format!("{} ", vocab::RAMP);
    let swapped = format!("{hi}-{lo}{}", vocab::PCT);
    vec![
        (
            format!("{ramp}{word}"),
            vec![DslEdit {
                offset: e.offset,
                length: 0,
                insert: ramp,
            }],
        ),
        (
            swapped.clone(),
            vec![DslEdit {
                offset: e.offset,
                length: e.length,
                insert: swapped,
            }],
        ),
    ]
}

/// `5..5x[hr>=170, !last](…)`: the fixed count its message names, with the trigger removed
/// (two edits, checked as one fix).
fn fixed_count(text: &str, e: &DslError, word: &str, max: f64) -> Option<Candidate> {
    if word.contains('$') {
        return None;
    }
    let count = format!("{max}{}", vocab::REPEAT_MARK);
    let mut edits = vec![DslEdit {
        offset: e.offset,
        length: e.length,
        insert: count.clone(),
    }];
    let tokens = lex(text).ok()?;
    let end = e.offset + e.length;
    let open = tokens.iter().position(|t| t.offset >= end)?;
    if tokens[open].kind == '[' && tokens[open].offset == end {
        let close = open + tokens[open..].iter().position(|t| t.kind == ']')?;
        let options: Vec<usize> = (open + 1..close)
            .filter(|&k| tokens[k].kind == 'w')
            .collect();
        let at = options.iter().position(|&k| {
            tokens[k]
                .text
                .get(..vocab::HR_AT_LEAST.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(vocab::HR_AT_LEAST))
        })?;
        let t = &tokens[options[at]];
        let (from, to) = if options.len() == 1 {
            (
                tokens[open].offset,
                tokens[close].offset + tokens[close].length,
            )
        } else if let Some(&next) = options.get(at + 1) {
            (t.offset, tokens[next].offset)
        } else {
            let prev = &tokens[options[at - 1]];
            (prev.offset + prev.length, t.offset + t.length)
        };
        edits.push(DslEdit {
            offset: from,
            length: to - from,
            insert: String::new(),
        });
    }
    Some((count, edits))
}

/// An unknown `$name`: the spaced form of a variable glued to a rep range's `x` (`$hix` →
/// `$hi x`) when `$hi` is declared, then the nearest variables declared above it.
fn variables(text: &str, e: &DslError, word: &str) -> Vec<String> {
    let Some(typed) = word.strip_prefix('$') else {
        return Vec::new();
    };
    let Ok(tokens) = lex(text) else {
        return Vec::new();
    };
    let declared: Vec<&str> = tokens
        .windows(2)
        .filter(|w| w[0].offset < e.offset && w[0].kind == 'w' && w[1].text == "=")
        .filter_map(|w| w[0].text.strip_prefix('$'))
        .collect();
    let mut out = Vec::new();
    let mark = vocab::REPEAT_MARK;
    if let Some(cut) = typed.len().checked_sub(mark.len())
        && let (Some(bare), Some(tail)) = (typed.get(..cut), typed.get(cut..))
        && tail.eq_ignore_ascii_case(mark)
        && declared.contains(&bare)
    {
        out.push(format!("${bare} {mark}"));
    }
    out.extend(
        nearest(typed, &declared)
            .into_iter()
            .map(|n| format!("${n}")),
    );
    out
}

/// `ramp aut-75%`: a ramp end near `auto`.
fn ramp_ends(word: &str) -> Vec<String> {
    let Some((from, to)) = word.split_once('-') else {
        return Vec::new();
    };
    let near = |end: &str| {
        let lower = end.to_ascii_lowercase();
        if !lower.is_empty() && lower.chars().all(|c| c.is_ascii_alphabetic()) {
            nearest(&lower, &vocab::RAMP_ENDS)
        } else {
            Vec::new()
        }
    };
    let mut out: Vec<String> = near(from)
        .into_iter()
        .map(|k| format!("{k}-{to}"))
        .collect();
    out.extend(near(to).into_iter().map(|k| format!("{from}-{k}")));
    out
}

/// `$thr=95%` → `$thr = 95%`, the spelling the message names.
fn spaced_equals(word: &str) -> Option<String> {
    let (lhs, rhs) = word.split_once('=')?;
    Some(
        [lhs.trim(), "=", rhs.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// `$b-30s` → `$b - 30s`: spaces around each operator that follows a value.
fn spaced_operators(word: &str) -> Option<String> {
    let is_op = |c: char| matches!(c, '+' | '-' | '*' | '/');
    let mut out = String::with_capacity(word.len() + 4);
    let mut prev: Option<char> = None;
    for c in word.chars() {
        if is_op(c) && prev.is_some_and(|p| !is_op(p)) {
            out.push(' ');
            out.push(c);
            out.push(' ');
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    (out != word).then_some(out)
}

/// `45-auto` → `45%-auto`: the `%` on each number beside a variable or `auto`.
fn percent_on_numbers(word: &str) -> Option<String> {
    let (from, to) = word.split_once('-')?;
    let is_number = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.');
    let pct = |s: &str| {
        if is_number(s) {
            format!("{s}{}", vocab::PCT)
        } else {
            s.to_owned()
        }
    };
    let fixed = format!("{}-{}", pct(from), pct(to));
    (fixed != word).then_some(fixed)
}

/// `45%-75%` → `45-75%`: one `%`, after the range.
fn one_percent(word: &str) -> Option<String> {
    let (from, to) = word.split_once('-')?;
    Some(format!("{}-{to}", from.strip_suffix(vocab::PCT)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("n{n}")
        }
    }

    /// ADR-0011 §2.6: at most 3 check parses per answer, whatever the candidates.
    #[test]
    fn an_answer_runs_at_most_three_check_parses() {
        // Four candidates: `$hi x`, then `$hi`, `$hia`, `$hib` (one edit each; `$hic` is the
        // fourth at that distance, past the 3 suggestions).
        let text =
            "$lo = 3\n$hi = 10\n$hia = 11\n$hib = 12\n$hic = 13\n\n$lo..$hix[hr>=170](5m 50%)";
        let (r, checks) = report(text, 280.0, &mut ids());
        assert!(matches!(r, DslReport::Invalid { .. }));
        assert_eq!(checks, MAX_FIX_CHECKS);
        // Five unused variables: three Remove checks, two hints without a fix.
        let text = "$a = 1m\n$b = 2m\n$c = 3m\n$d = 4m\n$e = 5m\n\n5m 50%";
        let (r, checks) = report(text, 280.0, &mut ids());
        let DslReport::Parsed { hints, .. } = r else {
            panic!("parses")
        };
        assert_eq!(checks, MAX_HINT_FIXES);
        assert_eq!(hints.len(), 5);
        assert_eq!(hints.iter().filter(|h| h.fixes.len() == 1).count(), 3);
        assert!(hints[3].fixes.is_empty() && hints[3].message.contains("first 3"));
        // A valid text without hints runs none.
        assert_eq!(report("5m 50%", 280.0, &mut ids()).1, 0);
    }

    #[test]
    fn touching_edits_join_and_overlapping_ones_refuse() {
        let e = |offset, length, insert: &str| DslEdit {
            offset,
            length,
            insert: insert.into(),
        };
        assert_eq!(
            merged(vec![e(3, 2, "b"), e(0, 3, "a")]),
            Some(vec![e(0, 5, "ab")])
        );
        assert_eq!(merged(vec![e(0, 3, ""), e(2, 1, "")]), None);
        assert_eq!(
            apply("a🚲bc", &[e(1, 2, "-"), e(5, 0, "!")]).as_deref(),
            Some("a-bc!")
        );
        assert_eq!(
            apply("a🚲", &[e(2, 0, "x")]),
            None,
            "inside a surrogate pair"
        );
    }
}
