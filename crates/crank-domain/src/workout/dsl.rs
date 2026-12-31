use super::vars::{
    self, ArithError, Env, NameFault, Slot, UseError, Value, apply, canonical_decimal, decimal,
    duration_seconds, name_fault, negate, use_message, use_value,
};
use super::{
    Cadence, DslDoc, DslError, DslErrorKind, Expr, MAX_EXPRESSION_DEPTH, MAX_VARIABLE_NAME,
    MAX_VARIABLES, NodeSpan, Num, OnUnreachable, Op, PowerTarget, Progression, RepeatNode, StepEnd,
    StepNode, Trigger, Unit, Until, VarDecl, WorkoutNode,
};
/// Maximum number of enclosing repeats accepted from untrusted text.
pub const MAX_NESTING_DEPTH: usize = 32;
/// The words of the DSL, one table per position (ADR-0011 §2.5). The parser matches its
/// keywords and units against these tables, case-insensitively, and the editor's suggestions
/// and completion read the same ones, so a keyword cannot exist in one and not the others.
/// Every entry is written in lower case, as canonical printing writes it.
///
/// Canonical printing writes the same entries, so each word is spelled in this module alone.
/// A table of one kind of word that the parser and the printer dispatch over carries what each
/// entry means (`DURATION_UNITS`' seconds, `TARGET_UNITS`' target, `PROGRESSION_UNITS`' unit,
/// `RECOVERY_FLAGS`' policy) and both read it by that meaning; a table derived from another is
/// built from it (`END_UNITS` from `DURATION_UNITS`); the other tables are made of the named
/// words that the parser and the printer read.
pub mod vocab {
    use super::{OnUnreachable, Unit};
    /// The step end that waits for the rider's lap button: `lap 50%`.
    pub const LAP: &str = "lap";
    /// The prefix of a heart-rate recovery end, `hr<140 2m..4m`.
    pub const HR_BELOW: &str = "hr<";
    /// Step ends written as a keyword (`lap`) or a keyword prefix (`hr<140`).
    pub const END_KEYWORDS: [&str; 2] = [LAP, HR_BELOW];
    /// The unit of a step that ends after an amount of work: `10kj`.
    pub const KJ: &str = "kj";
    /// The duration units, with their length in seconds, in the order a duration writes them
    /// (`1h30m`, `1m30s`): the parser, the exact seconds of a declaration and the printer read
    /// this table.
    pub const DURATION_UNITS: [(&str, u32); 3] = [("h", 3600), ("m", 60), ("s", 1)];
    /// The seconds unit, [`DURATION_UNITS`]' last entry (length 1 s), which a duration
    /// literal that is not whole seconds prints after its decimal.
    pub const SECONDS: &str = DURATION_UNITS[DURATION_UNITS.len() - 1].0;
    /// Units after a number at a step's end: the durations' (from [`DURATION_UNITS`]) and kJ.
    pub const END_UNITS: [&str; 4] = [
        DURATION_UNITS[0].0,
        DURATION_UNITS[1].0,
        DURATION_UNITS[2].0,
        KJ,
    ];
    /// A ramp between two powers: `ramp 50-75%`.
    pub const RAMP: &str = "ramp";
    /// A step without a power target (the trainer does not hold one): `5m free`.
    pub const FREE: &str = "free";
    /// Power targets written as a keyword.
    pub const TARGET_KEYWORDS: [&str; 2] = [RAMP, FREE];
    /// Percent of FTP: `95%`, and a range's or a ramp's ends (`50-75%`).
    pub const PCT: &str = "%";
    /// Watts: `250w`.
    pub const WATTS: &str = "w";
    /// A heart-rate target: `140bpm`.
    pub const BPM: &str = "bpm";
    /// What a number with a [`TARGET_UNITS`] unit targets.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TargetUnit {
        /// Percent of FTP, a decimal: `92.5%`.
        Pct,
        /// Watts, a whole number: `250w`.
        Watts,
        /// Beats per minute, a whole number: `140bpm`.
        Bpm,
    }
    impl TargetUnit {
        /// Whether the number before this unit may have a fraction (`92.5%`; not `250.5w`).
        #[must_use]
        pub const fn decimal(self) -> bool {
            matches!(self, Self::Pct)
        }
        /// This unit's word in [`TARGET_UNITS`].
        #[must_use]
        pub fn word(self) -> &'static str {
            TARGET_UNITS
                .iter()
                .find(|(_, u)| *u == self)
                .map_or("", |(w, _)| w)
        }
    }
    /// Units after a number at a step's target, with what each targets; the parser matches a
    /// target number against this table and the printer writes its unit from it.
    pub const TARGET_UNITS: [(&str, TargetUnit); 3] = [
        (PCT, TargetUnit::Pct),
        (WATTS, TargetUnit::Watts),
        (BPM, TargetUnit::Bpm),
    ];
    /// Cadence: `90rpm`, `85-95rpm`.
    pub const RPM: &str = "rpm";
    /// Units of a step's cadence.
    pub const CADENCE_UNITS: [&str; 1] = [RPM];
    /// The flags of an `hr<` recovery step, with what each does when the heart rate is not
    /// reached (the default `!lower` first, which canonical printing leaves out); the parser
    /// matches a flag against this table and the printer writes it from it.
    pub const RECOVERY_FLAGS: [(&str, OnUnreachable); 3] = [
        ("!lower", OnUnreachable::LowerPower),
        ("!cap", OnUnreachable::Cap),
        ("!coach", OnUnreachable::AskCoach),
    ];
    /// A ramp end the compiler pins to its neighbour (ADR-0008 §2.1): `ramp auto-75%`.
    pub const AUTO: &str = "auto";
    /// Keywords that stand for a ramp end.
    pub const RAMP_ENDS: [&str; 1] = [AUTO];
    /// The repeat option that drops the last repetition's final rest: `3x[!last](…)`.
    pub const SKIP_LAST: &str = "!last";
    /// Repeat options written as a keyword.
    pub const REPEAT_FLAGS: [&str; 1] = [SKIP_LAST];
    /// A ranged repeat's end condition, the prefix of `hr>=170` (ADR-0010 §2.3).
    pub const HR_AT_LEAST: &str = "hr>=";
    /// End conditions of a ranged repeat's options.
    pub const REPEAT_TRIGGERS: [&str; 1] = [HR_AT_LEAST];
    /// Units of a repeat's progression after a sign and a number (`+5w`, `-2%`), with the
    /// unit each adds per repetition, in the order canonical printing writes them; the parser
    /// matches an option against this table and the printer writes it from it.
    pub const PROGRESSION_UNITS: [(&str, Unit); 2] = [(WATTS, Unit::Watts), (PCT, Unit::Pct)];
    /// The mark of a repeat after its count: `3x(…)`, `$n x(…)`.
    pub const REPEAT_MARK: &str = "x";
    /// The separator of a rep range's two ends: `3..10x[hr>=170](…)` (ADR-0010 §2.3), and of
    /// an `hr<` step's two durations (`2m..4m`).
    pub const RANGE_MARK: &str = "..";
}
use vocab::{
    AUTO, CADENCE_UNITS, DURATION_UNITS, FREE, HR_AT_LEAST, HR_BELOW, KJ, LAP, PCT,
    PROGRESSION_UNITS, RAMP, RANGE_MARK, RECOVERY_FLAGS, REPEAT_MARK, RPM, SKIP_LAST, TARGET_UNITS,
    TargetUnit, WATTS,
};
/// `s` without its case-insensitive suffix `mark`, if it ends with it.
fn strip_mark<'a>(s: &'a str, mark: &str) -> Option<&'a str> {
    let cut = s.len().checked_sub(mark.len())?;
    s.get(cut..)
        .filter(|tail| tail.eq_ignore_ascii_case(mark))
        .map(|_| &s[..cut])
}
// The route grade-profile grammar (ADR-0005 §2.2.5) shares this lexer and its number rules.
#[derive(Clone)]
pub(crate) struct Token {
    pub(crate) kind: char,
    pub(crate) text: String,
    pub(crate) offset: usize,
    pub(crate) length: usize,
}
impl Token {
    fn error(&self, kind: DslErrorKind, message: impl Into<String>) -> DslError {
        DslError {
            kind,
            message: message.into(),
            offset: self.offset,
            length: self.length,
        }
    }
    /// An error selecting the bytes `start..end` of this word (UTF-16 span).
    fn error_at(
        &self,
        start: usize,
        end: usize,
        kind: DslErrorKind,
        message: impl Into<String>,
    ) -> DslError {
        let utf16 = |s: &str| s.encode_utf16().count();
        DslError {
            kind,
            message: message.into(),
            offset: self.offset + utf16(&self.text[..start]),
            length: utf16(&self.text[start..end]),
        }
    }
}
// ECMAScript whitespace differs from Rust's Unicode White_Space (notably FEFF/0085).
fn whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}
pub(crate) fn lex(src: &str) -> Result<Vec<Token>, DslError> {
    let mut chars = src.chars().peekable();
    let mut offset = 0;
    let mut tokens = Vec::new();
    while let Some(c) = chars.next() {
        let start = offset;
        offset += c.len_utf16();
        if c == '#' {
            while chars.peek().is_some_and(|c| *c != '\n') {
                if let Some(c) = chars.next() {
                    offset += c.len_utf16();
                }
            }
            continue;
        }
        let kind = match c {
            '\n' | ',' | ';' => ',',
            '(' | ')' | '[' | ']' => c,
            '"' => 's',
            c if whitespace(c) => continue,
            _ => 'w',
        };
        let mut text = String::new();
        if kind == 's' {
            loop {
                match chars.peek().copied() {
                    None | Some('\n') => {
                        return Err(Token {
                            kind,
                            text,
                            offset: start,
                            length: offset - start,
                        }
                        .error(DslErrorKind::UnterminatedLabel, "Unterminated label string"));
                    }
                    Some('"') => {
                        chars.next();
                        offset += 1;
                        break;
                    }
                    Some(c) => {
                        chars.next();
                        offset += c.len_utf16();
                        if c == '\\' && chars.peek().is_some() {
                            if let Some(c) = chars.next() {
                                text.push(c);
                                offset += c.len_utf16();
                            }
                        } else {
                            text.push(c);
                        }
                    }
                }
            }
        } else {
            text.push(c);
            if kind == 'w' {
                while chars
                    .peek()
                    .is_some_and(|c| !whitespace(*c) && !"()[],;\"#".contains(*c))
                {
                    if let Some(c) = chars.next() {
                        text.push(c);
                        offset += c.len_utf16();
                    }
                }
            }
        }
        let token = Token {
            kind,
            text,
            offset: start,
            length: offset - start,
        };
        if kind == 'w'
            && is_numeric_token(&token.text)
            && token
                .text
                .split(|c: char| !c.is_ascii_digit() && c != '.')
                .filter_map(|part| part.parse::<f64>().ok())
                .any(|n| !n.is_finite())
        {
            return Err(token.error(
                DslErrorKind::NumericOverflow,
                "Number exceeds finite numeric range",
            ));
        }
        tokens.push(token);
    }
    tokens.push(Token {
        kind: 'e',
        text: String::new(),
        offset,
        length: 0,
    });
    Ok(tokens)
}
// Only tokens shaped like a DSL number can overflow; any other word must reach the parser, which
// reports `UnknownToken` as TS does (#174). A sign is legal only on a repeat-progression
// increment (`+5w`, `-2%`: digits and `.` before `w`/`%`); an unsigned token is digits, `.`/`-`/
// `h`/`m`/`s` (ranges, durations), an optional `hr<` prefix, then an optional unit. TS also
// accepts an overflowing `hr<999…` and carries an infinite target; Rust reports it as
// `NumericOverflow` because compiled output must be finite (#160).
fn is_numeric_token(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if let Some(body) = lower.strip_prefix(['+', '-']) {
        let digits = PROGRESSION_UNITS
            .iter()
            .find_map(|(unit, _)| body.strip_suffix(unit))
            .unwrap_or("");
        return digits.starts_with(|c: char| c.is_ascii_digit())
            && digits.chars().all(|c| c.is_ascii_digit() || c == '.');
    }
    let body = lower.strip_prefix(HR_BELOW).unwrap_or(&lower);
    let body = [KJ, REPEAT_MARK]
        .into_iter()
        .chain(TARGET_UNITS.map(|(unit, _)| unit))
        .chain(CADENCE_UNITS)
        .find_map(|unit| body.strip_suffix(unit))
        .unwrap_or(body);
    body.starts_with(|c: char| c.is_ascii_digit())
        && body.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(c, '.' | '-')
                || DURATION_UNITS.iter().any(|(unit, _)| unit.contains(c))
        })
}
pub(crate) fn number(s: &str, decimal: bool) -> Option<f64> {
    let mut parts = s.split('.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    if !digits(parts.next()?) {
        return None;
    }
    if let Some(part) = parts.next()
        && (!decimal || !digits(part) || parts.next().is_some())
    {
        return None;
    }
    s.parse().ok()
}
pub(crate) fn suffix(s: &str, unit: &str, decimal: bool) -> Option<f64> {
    number(s.strip_suffix(unit)?, decimal)
}
fn range(s: &str, unit: &str, decimal: bool) -> Option<(f64, f64)> {
    let (lo, hi) = s.strip_suffix(unit)?.split_once('-')?;
    Some((number(lo, decimal)?, number(hi, decimal)?))
}
/// Parse an integer h/m/s duration word, case-insensitively; zero is allowed here.
#[must_use]
pub fn parse_duration_word(word: &str) -> Option<f64> {
    let word = word.to_ascii_lowercase();
    let mut rest = word.as_str();
    let mut total = 0.0;
    for (unit, scale) in DURATION_UNITS {
        if let Some((n, tail)) = rest.split_once(unit) {
            total += number(n, false)? * f64::from(scale);
            rest = tail;
        }
    }
    (!word.is_empty() && rest.is_empty()).then_some(total)
}
struct Parser<'a> {
    ids: &'a mut dyn FnMut() -> String,
    tokens: Vec<Token>,
    i: usize,
    /// The reference FTP of the implausible-power check; `None` reads without that check.
    ftp: Option<f64>,
    /// Declarations so far, with their values.
    decls: Vec<VarDecl>,
    env: Env,
    /// The head span of each node read so far, in pre-order (ADR-0011 §2.3).
    spans: Vec<NodeSpan>,
    /// Where each declaration of `decls` is.
    decl_spans: Vec<DeclSpan>,
}
/// An expression as read: its tree, its value and its tree depth.
struct Read {
    expr: Expr,
    value: Value,
    depth: usize,
}
/// A repeat's head: its count (the maximum of a range) as written, the words that wrote it,
/// and its rep range, if it has one (ADR-0010 §2.3).
struct Head {
    count: Num,
    text: String,
    range: Option<RangeHead>,
}
/// A rep range as read: its lower bound and the span of the words `min..max x`.
struct RangeHead {
    min: Num,
    offset: usize,
    length: usize,
}
impl RangeHead {
    fn error(&self, kind: DslErrorKind, message: impl Into<String>) -> DslError {
        DslError {
            kind,
            message: message.into(),
            offset: self.offset,
            length: self.length,
        }
    }
}
/// The two ends of a word that writes a rep range, `END ".." END` with an optional glued `x`:
/// each end is digits or a `$` word (ADR-0010 §2.3). `None` for any other word, which keeps
/// today's meaning (a step's end, or its error).
fn range_parts(word: &str) -> Option<(&str, &str)> {
    let (lo, hi) = word.split_once(RANGE_MARK)?;
    let end =
        |p: &str| p.starts_with('$') || (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let bare = strip_mark(hi, REPEAT_MARK)
        .filter(|h| !h.starts_with('$'))
        .unwrap_or(hi);
    (end(lo) && end(bare)).then_some((lo, hi))
}
/// A field read from a word: as written (`Num`) and as its value (the use's rounded literal).
struct Field {
    num: Num,
    value: f64,
    unit: Unit,
}
fn expected_value(t: &Token) -> DslError {
    let message = if t.kind == 'e' || t.kind == ',' {
        "Expected a value (95%, 250w, 4m, 3) or a variable".to_owned()
    } else {
        format!(
            "Expected a value (95%, 250w, 4m, 3) or a variable; got '{}'",
            t.text
        )
    };
    t.error(DslErrorKind::ExpectedExpression, message)
}
fn expected_operator(t: &Token) -> DslError {
    t.error(
        DslErrorKind::ExpectedOperator,
        format!(
            "Expected an operator (+, -, *, /) or the end of the declaration; got '{}'",
            t.text
        ),
    )
}
const OPERATORS: [char; 4] = ['+', '-', '*', '/'];
fn op_of(text: &str) -> Option<Op> {
    match text {
        "+" => Some(Op::Add),
        "-" => Some(Op::Sub),
        "*" => Some(Op::Mul),
        "/" => Some(Op::Div),
        _ => None,
    }
}
fn arith_kind(e: ArithError) -> DslErrorKind {
    match e {
        ArithError::Overflow => DslErrorKind::NumericOverflow,
        ArithError::DivisionByZero => DslErrorKind::DivisionByZero,
        ArithError::Units {
            op: Op::Add | Op::Sub,
            ..
        } => DslErrorKind::MismatchedUnits,
        ArithError::Units { op: Op::Mul, .. } => DslErrorKind::InvalidProduct,
        ArithError::Units { op: Op::Div, .. } => DslErrorKind::InvalidQuotient,
    }
}
/// The bytes of an `auto` in a target word outside `ramp`: the whole word, or one side of
/// its `-` (`auto-80%`), which a ramp alone may hold.
fn auto_part(word: &str) -> Option<(usize, usize)> {
    if word.eq_ignore_ascii_case(AUTO) {
        return Some((0, word.len()));
    }
    let (l, r) = word.split_once('-')?;
    if l.eq_ignore_ascii_case(AUTO) {
        Some((0, l.len()))
    } else if r.eq_ignore_ascii_case(AUTO) {
        Some((l.len() + 1, word.len()))
    } else {
        None
    }
}
/// The refusal of a word no step attribute reads: `auto` outside a ramp names the ramp end it
/// belongs in (ADR-0008 §2.14), anything else is an unknown token.
fn unknown_word(a: &Token) -> DslError {
    if let Some((start, end)) = auto_part(&a.text) {
        return a.error_at(
            start,
            end,
            DslErrorKind::AutoOutsideRamp,
            "'auto' is only a ramp end, e.g. ramp auto-75%",
        );
    }
    a.error(
        DslErrorKind::UnknownToken,
        format!("Unknown token '{}'", a.text),
    )
}
/// The field of `p` that a progression in `unit` (a [`PROGRESSION_UNITS`] entry) sets.
fn per_rep(p: &Progression, unit: Unit) -> Option<&Option<Num>> {
    match unit {
        Unit::Watts => Some(&p.watts_per_rep),
        Unit::Pct => Some(&p.pct_per_rep),
        Unit::Seconds | Unit::Number => None,
    }
}
/// [`per_rep`], to set.
fn per_rep_mut(p: &mut Progression, unit: Unit) -> Option<&mut Option<Num>> {
    match unit {
        Unit::Watts => Some(&mut p.watts_per_rep),
        Unit::Pct => Some(&mut p.pct_per_rep),
        Unit::Seconds | Unit::Number => None,
    }
}
/// `NUMBER "%"` on its own (`60%`), as a % FTP value.
fn pct_literal(text: &str) -> Option<f64> {
    suffix(&text.to_ascii_lowercase(), PCT, true)
}
impl Parser<'_> {
    fn peek(&self) -> &Token {
        &self.tokens[self.i]
    }
    fn next(&mut self) -> Token {
        let t = self.peek().clone();
        if t.kind != 'e' {
            self.i += 1;
        }
        t
    }
    /// The span from `start` (a UTF-16 offset) to the end of the last word read.
    fn span_from(&self, start: usize) -> NodeSpan {
        let last = &self.tokens[self.i.saturating_sub(1)];
        NodeSpan {
            offset: start,
            length: (last.offset + last.length).saturating_sub(start),
        }
    }
    /// Whether the next word starts a declaration: `$name =`, or a `$` word holding `=`.
    fn at_declaration(&self) -> bool {
        let t = self.peek();
        t.kind == 'w'
            && t.text.starts_with('$')
            && (t.text.contains('=')
                || self
                    .tokens
                    .get(self.i + 1)
                    .is_some_and(|n| n.kind == 'w' && n.text.starts_with('=')))
    }
    fn seq(&mut self, open: Option<&Token>, depth: usize) -> Result<Vec<WorkoutNode>, DslError> {
        let mut nodes = Vec::new();
        loop {
            while self.peek().kind == ',' {
                self.next();
            }
            if self.at_declaration() {
                if open.is_some() || !nodes.is_empty() {
                    let t = self.peek();
                    let end = t.text.find('=').unwrap_or(t.text.len());
                    return Err(t.error_at(
                        0,
                        end,
                        DslErrorKind::DeclarationAfterBlock,
                        "Variables are declared before the first block",
                    ));
                }
                self.declaration()?;
                continue;
            }
            let t = self.peek();
            match t.kind {
                'e' => {
                    return open.map_or(Ok(nodes), |o| {
                        Err(o.error(DslErrorKind::UnclosedRepeat, "Unclosed '(' — missing ')'"))
                    });
                }
                ')' => {
                    return if open.is_some() {
                        Ok(nodes)
                    } else {
                        Err(t.error(DslErrorKind::UnexpectedToken, "Unexpected ')'"))
                    };
                }
                _ => nodes.push(self.item(depth)?),
            }
            let after = self.peek();
            if !matches!(after.kind, ',' | 'e' | ')') {
                return Err(after.error(
                    DslErrorKind::MissingSeparator,
                    format!(
                        "Unexpected '{}' — separate items with ',', ';' or a newline",
                        after.text
                    ),
                ));
            }
        }
    }
    fn item(&mut self, depth: usize) -> Result<WorkoutNode, DslError> {
        let label = (self.peek().kind == 's').then(|| self.next());
        if let Some(l) = label.as_ref().filter(|_| self.at_declaration()) {
            return Err(l.error(
                DslErrorKind::LabelledDeclaration,
                "A declaration has no label — put the label on a block",
            ));
        }
        let label = label.map(|l| l.text);
        let t = self.next();
        if t.kind != 'w' {
            // Bare EOF is excluded by seq; only a dangling label reaches EOF here.
            return Err(t.error(
                if t.kind == 'e' {
                    DslErrorKind::MissingItemAfterLabel
                } else {
                    DslErrorKind::UnexpectedToken
                },
                if t.kind == 'e' {
                    "Expected a step or repeat after the label".into()
                } else {
                    format!("Unexpected '{}'", t.text)
                },
            ));
        }
        if let Some(head) = self.repeat_head(&t, depth)? {
            self.repeat(head, &t, label, depth).map(WorkoutNode::Repeat)
        } else {
            let step = self.step(&t, label)?;
            // A step has no children, so its span comes right after its parent's: pre-order.
            let span = self.span_from(t.offset);
            self.spans.push(span);
            Ok(WorkoutNode::Step(step))
        }
    }
    /// A repeat's count and the words that wrote it: `3x`, or `$n x` (two words, ADR-0008
    /// §2.9); `None` for a step. Kept out of the recursive `seq`/`item`/`repeat` frames, which
    /// bound the stack at the deepest nesting.
    #[inline(never)]
    fn repeat_head(&mut self, t: &Token, depth: usize) -> Result<Option<Head>, DslError> {
        if let Some((lo, hi)) = range_parts(&t.text) {
            Self::nesting(t, depth)?;
            return self.range_head(t, lo, hi).map(Some);
        }
        if let Some(count) = suffix(&t.text.to_ascii_lowercase(), REPEAT_MARK, false) {
            Self::nesting(t, depth)?;
            if count < 1.0 {
                return Err(t.error(
                    DslErrorKind::InvalidRepeatCount { count },
                    "Repeat count must be ≥ 1",
                ));
            }
            return Ok(Some(Head {
                count: Num::Lit(count),
                text: t.text.clone(),
                range: None,
            }));
        }
        if t.text.starts_with('$')
            && self.peek().kind == 'w'
            && self.peek().text.eq_ignore_ascii_case(REPEAT_MARK)
        {
            Self::nesting(t, depth)?;
            let count = self.use_var(t, 0, t.text.len(), Slot::Count)?;
            let x = self.next();
            return Ok(Some(Head {
                count: count.num,
                text: format!("{} {}", t.text, x.text),
                range: None,
            }));
        }
        Ok(None)
    }
    /// One end of a rep range at bytes `start..start + part.len()` of `t`: a count or a count
    /// variable, as written and as its value.
    fn range_end(&self, t: &Token, start: usize, part: &str) -> Result<(Num, f64), DslError> {
        if part.starts_with('$') {
            let f = self.use_var(t, start, start + part.len(), Slot::Count)?;
            return Ok((f.num, f.value));
        }
        let n = number(part, false).unwrap_or(f64::NAN);
        if !n.is_finite() {
            return Err(t.error_at(
                start,
                start + part.len(),
                DslErrorKind::NumericOverflow,
                "Number exceeds finite numeric range",
            ));
        }
        if n < 1.0 {
            return Err(t.error_at(
                start,
                start + part.len(),
                DslErrorKind::InvalidRepeatCount { count: n },
                "Repeat count must be ≥ 1",
            ));
        }
        Ok((Num::Lit(n), n))
    }
    /// A rep range `lo..hi` (the word `t`, ADR-0010 §2.3): `x` glued after a number upper end,
    /// spaced after a variable one, as for a count (ADR-0008 §2.9); `1 ≤ min < max`.
    fn range_head(&mut self, t: &Token, lo: &str, hi: &str) -> Result<Head, DslError> {
        let spaced = self.peek().kind == 'w' && self.peek().text.eq_ignore_ascii_case(REPEAT_MARK);
        let hi_start = t.text.len() - hi.len();
        let (hi, glued) = match strip_mark(hi, REPEAT_MARK) {
            Some(h) if !hi.starts_with('$') => (h, true),
            _ => (hi, false),
        };
        let range_text = &t.text[..hi_start + hi.len()];
        if !hi.starts_with('$') && !glued {
            let fix = format!("{range_text}x(…)");
            return Err(t.error(
                DslErrorKind::MissingUnit,
                if spaced {
                    format!("Write the 'x' right after the number: {fix}")
                } else {
                    format!("'{range_text}' needs an 'x' for a repeat: {fix}")
                },
            ));
        }
        let (min, min_v) = self.range_end(t, 0, lo)?;
        let (max, max_v) = self.range_end(t, hi_start, hi)?;
        if hi.starts_with('$') && !spaced {
            return Err(t.error(
                DslErrorKind::MissingUnit,
                format!("'{range_text}' needs ' x' for a repeat: {range_text} x(…)"),
            ));
        }
        let (text, length) = if glued {
            (t.text.clone(), t.length)
        } else {
            let x = self.next();
            (
                format!("{} {}", t.text, x.text),
                x.offset + x.length - t.offset,
            )
        };
        let range = RangeHead {
            min,
            offset: t.offset,
            length,
        };
        if min_v >= max_v {
            let (a, b) = (fmt_whole(min_v), fmt_whole(max_v));
            return Err(range.error(
                DslErrorKind::InvalidRepRange {
                    min: min_v,
                    max: max_v,
                },
                format!(
                    "A rep range needs min below max ({a}..{b}); write {b}x(…) for a fixed count"
                ),
            ));
        }
        Ok(Head {
            count: max,
            text,
            range: Some(range),
        })
    }
    fn nesting(t: &Token, depth: usize) -> Result<(), DslError> {
        if depth == MAX_NESTING_DEPTH {
            return Err(t.error(
                DslErrorKind::NestingTooDeep {
                    max: MAX_NESTING_DEPTH,
                },
                format!("Repeat nesting exceeds {MAX_NESTING_DEPTH} levels"),
            ));
        }
        Ok(())
    }
    fn repeat(
        &mut self,
        head: Head,
        t: &Token,
        label: Option<String>,
        depth: usize,
    ) -> Result<RepeatNode, DslError> {
        let mut node = RepeatNode {
            id: (self.ids)(),
            label,
            count: head.count,
            children: Vec::new(),
            progression: None,
            skip_last_rest: None,
            until: None,
        };
        let trigger = if self.peek().kind == '[' {
            self.options(&mut node, head.range.is_some())?
        } else {
            None
        };
        if let Some(range) = head.range {
            let Some(trigger) = trigger else {
                return Err(range.error(
                    DslErrorKind::RangeWithoutTrigger,
                    "A rep range needs an end condition, e.g. 3..10x[hr>=170](…)",
                ));
            };
            node.until = Some(Until {
                min: range.min,
                trigger,
            });
        }
        // The head, count and options, is read: its span goes before its children's.
        let span = self.span_from(t.offset);
        self.spans.push(span);
        let open = self.next();
        if open.kind != '(' {
            return Err(open.error(
                DslErrorKind::MissingRepeatBody,
                format!("Expected '(' after '{}'", head.text),
            ));
        }
        node.children = self.seq(Some(&open), depth + 1)?;
        let close = self.next();
        if node.children.is_empty() {
            return Err(DslError {
                kind: DslErrorKind::EmptyRepeat,
                message: "Empty repeat".into(),
                offset: t.offset,
                length: close.offset + 1 - t.offset,
            });
        }
        Ok(node)
    }
    /// `[…]` repeat options into `node`, and the end condition of a ranged repeat (`ranged`);
    /// out of line for the same stack bound as `repeat_head`.
    #[inline(never)]
    fn options(
        &mut self,
        node: &mut RepeatNode,
        ranged: bool,
    ) -> Result<Option<Trigger>, DslError> {
        let open = self.next();
        let mut prog = Progression::default();
        let mut trigger: Option<(Trigger, String)> = None;
        loop {
            let o = self.next();
            match o.kind {
                ']' => break,
                ',' => continue,
                'e' => {
                    return Err(
                        open.error(DslErrorKind::UnclosedOptions, "Unclosed '[' — missing ']'")
                    );
                }
                'w' => {}
                _ => {
                    return Err(o.error(
                        DslErrorKind::UnexpectedRepeatOption,
                        format!("Unexpected '{}' in repeat options", o.text),
                    ));
                }
            }
            if o.text.starts_with("+$") {
                let f = self.use_var(&o, 1, o.text.len(), Slot::Progression)?;
                let unit = self.env.get(&o.text[2..]).map(|v| v.unit);
                if unit == Some(Unit::Watts) {
                    prog.watts_per_rep = Some(f.num);
                } else {
                    prog.pct_per_rep = Some(f.num);
                }
                continue;
            }
            if let Some(name) = o
                .text
                .strip_prefix("-$")
                .or_else(|| o.text.strip_prefix('$'))
            {
                return Err(o.error(
                    DslErrorKind::InvalidProgressionVariable,
                    if o.text.starts_with('-') {
                        format!(
                            "Write a falling progression as a negative variable: ${name} = -5w, then [+${name}]"
                        )
                    } else {
                        format!("Write a progression variable with its sign: [+${name}]")
                    },
                ));
            }
            let x = o.text.to_ascii_lowercase();
            if let Some(t) = self.trigger(&o)? {
                if !ranged {
                    return Err(o.error(
                        DslErrorKind::TriggerWithoutRange,
                        format!("'{}' needs a rep range, e.g. 3..10x[hr>=170](…)", o.text),
                    ));
                }
                if let Some((_, first)) = &trigger {
                    return Err(o.error(
                        DslErrorKind::DuplicateTrigger,
                        format!(
                            "A repeat has one end condition ('{first}'); remove '{}'",
                            o.text
                        ),
                    ));
                }
                trigger = Some((t, o.text.clone()));
                continue;
            }
            let signed = |unit| {
                let (sign, tail) = x.split_at_checked(1)?;
                let factor = match sign {
                    "+" => 1.0,
                    "-" => -1.0,
                    _ => return None,
                };
                Some(factor * suffix(tail, unit, true)?)
            };
            let step = PROGRESSION_UNITS
                .iter()
                .find_map(|&(word, unit)| Some((unit, signed(word)?)));
            if let Some((field, v)) =
                step.and_then(|(unit, v)| Some((per_rep_mut(&mut prog, unit)?, v)))
            {
                *field = Some(Num::Lit(v));
            } else if x == SKIP_LAST {
                node.skip_last_rest = Some(true);
            } else {
                return Err(o.error(
                    DslErrorKind::UnknownRepeatOption,
                    format!("Unknown repeat option '{}' (use +5w, +2%, !last)", o.text),
                ));
            }
        }
        if prog != Progression::default() {
            node.progression = Some(prog);
        }
        Ok(trigger.map(|(t, _)| t))
    }
    /// A repeat option that is an end condition, `hr>=N` or `hr>=$v` (ADR-0010 §2.3); `None`
    /// for any other word.
    fn trigger(&self, o: &Token) -> Result<Option<Trigger>, DslError> {
        const HR: &str = HR_AT_LEAST;
        if !o
            .text
            .get(..HR.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(HR))
        {
            return Ok(None);
        }
        let rest = &o.text[HR.len()..];
        if rest.starts_with('$') {
            let f = self.use_var(o, HR.len(), o.text.len(), Slot::Bpm)?;
            return Ok(Some(Trigger::HrAtLeast { bpm: f.num }));
        }
        let Some(bpm) = number(rest, false) else {
            return Ok(None);
        };
        if !bpm.is_finite() {
            return Err(o.error(
                DslErrorKind::NumericOverflow,
                "Number exceeds finite numeric range",
            ));
        }
        Ok(Some(Trigger::HrAtLeast { bpm: Num::Lit(bpm) }))
    }
    fn end(&mut self, t: &Token) -> Result<StepEnd, DslError> {
        if t.text.starts_with('$') {
            // A duration variable; 0 s is the compiler's `InvalidDuration`, as ADR-0008 §2.8 says.
            let f = self.use_var(t, 0, t.text.len(), Slot::Duration)?;
            return Ok(StepEnd::Time { s: f.num });
        }
        let w = t.text.to_ascii_lowercase();
        if let Some(s) = parse_duration_word(&w) {
            if !s.is_finite() {
                return Err(t.error(
                    DslErrorKind::NumericOverflow,
                    "Duration exceeds finite numeric range",
                ));
            }
            return if s <= 0.0 {
                Err(t.error(DslErrorKind::NonPositiveDuration, "Duration must be > 0"))
            } else {
                Ok(StepEnd::Time { s: Num::Lit(s) })
            };
        }
        if let Some(kj) = suffix(&w, KJ, true) {
            return Ok(StepEnd::Kj { kj });
        }
        if w == LAP {
            return Ok(StepEnd::Lap);
        }
        if let Some(target_bpm) = w.strip_prefix(HR_BELOW).and_then(|s| number(s, false)) {
            let rt = self.peek().clone();
            let bounds = match rt.text.split_once(RANGE_MARK).filter(|_| rt.kind == 'w') {
                Some((lo, hi)) => {
                    let lo = self.bound(&rt, 0, lo)?;
                    let hi = self.bound(&rt, rt.text.len() - hi.len(), hi)?;
                    lo.zip(hi)
                }
                None => None,
            };
            let Some((min, max)) = bounds else {
                return Err(if rt.kind == 'w' { &rt } else { t }.error(
                    DslErrorKind::MissingRecoveryBounds,
                    format!("Expected min..max duration after '{}', e.g. 2m..4m", t.text),
                ));
            };
            let rt = self.next();
            let (min_s, max_s) = (min.value, max.value);
            if !min_s.is_finite() || !max_s.is_finite() {
                return Err(rt.error(
                    DslErrorKind::NumericOverflow,
                    "Duration exceeds finite numeric range",
                ));
            }
            if min_s > max_s {
                return Err(rt.error(
                    DslErrorKind::ReversedRecoveryBounds { min_s, max_s },
                    "Min duration is longer than max",
                ));
            }
            return Ok(StepEnd::HrRecovery {
                target_bpm,
                min_s: min.num,
                max_s: max.num,
                on_unreachable: OnUnreachable::LowerPower,
            });
        }
        let (kind, message) = if number(&w, false).is_some() {
            (
                DslErrorKind::MissingUnit,
                format!(
                    "'{}' needs a unit: 30s, 4m, 1h, 10kj — or '{}x(...)' for a repeat",
                    t.text, t.text
                ),
            )
        } else {
            (
                DslErrorKind::InvalidStepEnd,
                format!(
                    "Expected a duration (30s, 4m, 1m30s), kJ (10kj), 'lap', 'hr<N' or a repeat (3x(...)); got '{}'",
                    t.text
                ),
            )
        };
        Err(t.error(kind, message))
    }
    // ---- variables (ADR-0008 §2.6–§2.9) ----------------------------------------------------
    fn check_name(t: &Token, start: usize, end: usize) -> Result<(), DslError> {
        let name = &t.text[start + 1..end];
        let (kind, message) = match name_fault(name) {
            None => return Ok(()),
            Some(NameFault::Start) => (
                DslErrorKind::InvalidVariableName,
                "A variable name starts with a letter, e.g. $thr, $rest_2".to_owned(),
            ),
            Some(NameFault::Chars) => (
                DslErrorKind::InvalidVariableName,
                "A variable name has only letters, digits and '_', e.g. $thr, $rest_2".to_owned(),
            ),
            Some(NameFault::TooLong) => (
                DslErrorKind::VariableNameTooLong {
                    max: MAX_VARIABLE_NAME,
                },
                format!("A variable name has at most {MAX_VARIABLE_NAME} characters"),
            ),
        };
        Err(t.error_at(start, end, kind, message))
    }
    /// The use of the variable at bytes `start..end` of `t` in `slot`, checked with its span.
    fn use_var(&self, t: &Token, start: usize, end: usize, slot: Slot) -> Result<Field, DslError> {
        Self::check_name(t, start, end)?;
        let name = &t.text[start + 1..end];
        let Some(v) = self.env.get(name) else {
            return Err(t.error_at(
                start,
                end,
                DslErrorKind::UnknownVariable,
                format!(
                    "Unknown variable '${name}' — declare it before the first block, e.g. ${name} = 95%"
                ),
            ));
        };
        let (unit, value) = use_value(slot, v).map_err(|e| {
            let kind = match e {
                UseError::Type => DslErrorKind::VariableTypeMismatch,
                UseError::Negative if v.unit == Unit::Seconds => DslErrorKind::NegativeDuration,
                UseError::Negative => DslErrorKind::NegativePower,
                UseError::Fractional => DslErrorKind::FractionalDuration,
                UseError::Count => DslErrorKind::InvalidRepeatCount {
                    count: vars::show(&v.r).parse().unwrap_or(f64::NAN),
                },
                UseError::Overflow => DslErrorKind::NumericOverflow,
            };
            let message = use_message(name, slot, e, v);
            // A ramp's or a range's type error names the form, so it selects the whole word.
            if matches!(e, UseError::Type) && matches!(slot, Slot::RampEnd | Slot::RangeEnd) {
                t.error(kind, message)
            } else {
                t.error_at(start, end, kind, message)
            }
        })?;
        Ok(Field {
            num: Num::var(name),
            value,
            unit,
        })
    }
    /// One `hr<` bound of `rt` at byte `start`: a duration word or a duration variable.
    fn bound(&self, rt: &Token, start: usize, part: &str) -> Result<Option<Field>, DslError> {
        if part.starts_with('$') {
            return self
                .use_var(rt, start, start + part.len(), Slot::Duration)
                .map(Some);
        }
        Ok(parse_duration_word(part).map(|s| Field {
            num: Num::Lit(s),
            value: s,
            unit: Unit::Seconds,
        }))
    }
    /// A target word holding a `$`: a variable on its own, or a range with one.
    fn var_target(&self, a: &Token) -> Result<PowerTarget, DslError> {
        if auto_part(&a.text).is_some() {
            return Err(unknown_word(a));
        }
        if let Some(pt) = self.pair(a, false)? {
            return Ok(pt);
        }
        if a.text.starts_with('$') {
            let f = self.use_var(a, 0, a.text.len(), Slot::Power)?;
            return Ok(if f.unit == Unit::Watts {
                PowerTarget::Watts { value: f.num }
            } else {
                PowerTarget::PctFtp { value: f.num }
            });
        }
        Err(a.error(
            DslErrorKind::UnknownToken,
            format!("Unknown token '{}'", a.text),
        ))
    }
    /// The new form of a range or a ramp's ends (`$lo-$hi`, `$a-75%`), each number with its own
    /// `%`; `None` for a word of neither form. `60%-80%` is refused with today's spelling.
    fn pair(&self, t: &Token, ramp: bool) -> Result<Option<PowerTarget>, DslError> {
        let Some((l, r)) = t.text.split_once('-') else {
            return Ok(None);
        };
        let what = if ramp { "ramp " } else { "" };
        let (lvar, rvar) = (l.starts_with('$'), r.starts_with('$'));
        // `auto` is a ramp end only (ADR-0008 §2.1); `step` refuses it anywhere else.
        let (lauto, rauto) = (
            ramp && l.eq_ignore_ascii_case(AUTO),
            ramp && r.eq_ignore_ascii_case(AUTO),
        );
        if !lvar && !rvar && !lauto && !rauto {
            return match (pct_literal(l), pct_literal(r)) {
                (Some(_), Some(_)) => Err(t.error(
                    DslErrorKind::RedundantPercent,
                    format!(
                        "Write a {} between two numbers as {what}{}-{}%",
                        if ramp { "ramp" } else { "range" },
                        &l[..l.len() - 1],
                        &r[..r.len() - 1]
                    ),
                )),
                _ => Ok(None),
            };
        }
        let slot = if ramp { Slot::RampEnd } else { Slot::RangeEnd };
        // `Some(None)` is an `auto` end; `None` a word of neither form.
        let side = |part: &str, start: usize| -> Result<Option<Option<Field>>, DslError> {
            if ramp && part.eq_ignore_ascii_case(AUTO) {
                return Ok(Some(None));
            }
            if part.starts_with('$') {
                return self
                    .use_var(t, start, start + part.len(), slot)
                    .map(|f| Some(Some(f)));
            }
            if let Some(v) = pct_literal(part) {
                return Ok(Some(Some(Field {
                    num: Num::Lit(v),
                    value: v,
                    unit: Unit::Pct,
                })));
            }
            if number(part, true).is_some() {
                let shown = |p: &str| {
                    if p.eq_ignore_ascii_case(AUTO) {
                        AUTO.to_owned()
                    } else {
                        p.to_owned()
                    }
                };
                let (l, r) = (shown(l), shown(r));
                let fix = if start == 0 {
                    format!("{what}{l}%-{r}")
                } else {
                    format!("{what}{l}-{r}%")
                };
                let next_to = if lauto || rauto {
                    "in a ramp with 'auto'"
                } else {
                    "next to a variable"
                };
                return Err(t.error(
                    DslErrorKind::MissingPercent,
                    format!("Write the % on the number {next_to}, e.g. {fix}"),
                ));
            }
            Ok(None)
        };
        let Some(lo) = side(l, 0)? else {
            return Ok(None);
        };
        let Some(hi) = side(r, l.len() + 1)? else {
            return Ok(None);
        };
        let (lo, hi) = match (lo, hi) {
            (Some(lo), Some(hi)) => (lo, hi),
            (lo, hi) => {
                return Ok(Some(PowerTarget::AutoRamp {
                    from: lo.map(|f| f.num),
                    to: hi.map(|f| f.num),
                }));
            }
        };
        if ramp {
            return Ok(Some(PowerTarget::Ramp {
                from: lo.num,
                to: hi.num,
            }));
        }
        if lo.value > hi.value {
            return Err(t.error(
                DslErrorKind::ReversedPowerRange,
                vars::reversed_range_message(lo.value, hi.value),
            ));
        }
        Ok(Some(PowerTarget::Range {
            lo: lo.num,
            hi: hi.num,
        }))
    }
    /// `t` with every reference replaced by the value its use gives (for the parser's checks).
    fn resolved(&self, t: &PowerTarget) -> PowerTarget {
        let value = |n: &Num, slot| match n {
            Num::Lit(v) => Num::Lit(*v),
            Num::Var { var } => Num::Lit(
                self.env
                    .get(var)
                    .and_then(|v| use_value(slot, v).ok())
                    .map_or(0., |(_, v)| v),
            ),
        };
        match t {
            PowerTarget::PctFtp { value: v } => PowerTarget::PctFtp {
                value: value(v, Slot::Power),
            },
            PowerTarget::Watts { value: v } => PowerTarget::Watts {
                value: value(v, Slot::Power),
            },
            PowerTarget::Range { lo, hi } => PowerTarget::Range {
                lo: value(lo, Slot::RangeEnd),
                hi: value(hi, Slot::RangeEnd),
            },
            PowerTarget::Ramp { from, to } => PowerTarget::Ramp {
                from: value(from, Slot::RampEnd),
                to: value(to, Slot::RampEnd),
            },
            PowerTarget::AutoRamp { from, to } => PowerTarget::AutoRamp {
                from: from.as_ref().map(|n| value(n, Slot::RampEnd)),
                to: to.as_ref().map(|n| value(n, Slot::RampEnd)),
            },
            other => other.clone(),
        }
    }
    /// `$name = expr`; the caller has seen the `$` word and the `=` (or a word holding it).
    fn declaration(&mut self) -> Result<(), DslError> {
        let name_tok = self.next();
        if let Some((lhs, rhs)) = name_tok.text.split_once('=') {
            return Err(name_tok.error(
                DslErrorKind::UnspacedEquals,
                format!("Put spaces around '=': {lhs} = {rhs}"),
            ));
        }
        let eq = self.next();
        if eq.text != "=" {
            return Err(eq.error(
                DslErrorKind::UnspacedEquals,
                format!(
                    "Put spaces around '=': {} = {}",
                    name_tok.text,
                    &eq.text[1..]
                ),
            ));
        }
        Self::check_name(&name_tok, 0, name_tok.text.len())?;
        let name = name_tok.text[1..].to_owned();
        if self.decls.len() == MAX_VARIABLES {
            return Err(name_tok.error(
                DslErrorKind::TooManyVariables { max: MAX_VARIABLES },
                format!("At most {MAX_VARIABLES} variables can be declared"),
            ));
        }
        if self.env.contains(&name) {
            return Err(name_tok.error(
                DslErrorKind::DuplicateVariable,
                format!("'${name}' is already declared"),
            ));
        }
        let read = self.expr(0)?;
        let line = self.span_from(name_tok.offset);
        let after = self.peek();
        if !matches!(after.kind, ',' | 'e') {
            return Err(expected_operator(after));
        }
        let line_end = if after.kind == ',' {
            after.offset + after.length
        } else {
            line.offset + line.length
        };
        self.decl_spans.push(DeclSpan {
            name: NodeSpan {
                offset: name_tok.offset,
                length: name_tok.length,
            },
            line: NodeSpan {
                offset: line.offset,
                length: line_end - line.offset,
            },
        });
        self.env.insert(name.clone(), read.value);
        self.decls.push(VarDecl {
            name,
            expr: read.expr,
        });
        Ok(())
    }
    fn deeper(t: &Token, depth: usize) -> Result<usize, DslError> {
        if depth > MAX_EXPRESSION_DEPTH {
            return Err(t.error(
                DslErrorKind::ExpressionTooDeep {
                    max: MAX_EXPRESSION_DEPTH,
                },
                format!("Expression nesting exceeds {MAX_EXPRESSION_DEPTH} levels"),
            ));
        }
        Ok(depth)
    }
    fn binary(op_tok: &Token, op: Op, l: Read, r: Read) -> Result<Read, DslError> {
        let depth = Self::deeper(op_tok, 1 + l.depth.max(r.depth))?;
        let value =
            apply(op, l.value, r.value).map_err(|e| op_tok.error(arith_kind(e), e.message()))?;
        Ok(Read {
            expr: Expr::Bin {
                op,
                l: Box::new(l.expr),
                r: Box::new(r.expr),
            },
            value,
            depth,
        })
    }
    fn neg(t: &Token, inner: Read) -> Result<Read, DslError> {
        let depth = Self::deeper(t, inner.depth + 1)?;
        let value = negate(inner.value).map_err(|e| t.error(arith_kind(e), e.message()))?;
        Ok(Read {
            expr: Expr::Neg {
                expr: Box::new(inner.expr),
            },
            value,
            depth,
        })
    }
    fn peek_op(&self, ops: [Op; 2]) -> Option<Op> {
        let t = self.peek();
        (t.kind == 'w')
            .then(|| op_of(&t.text))
            .flatten()
            .filter(|op| ops.contains(op))
    }
    /// `term { ("+" | "-") term }`; `nest` counts the parentheses and prefix minus words
    /// being read, so recursion stays within the bound.
    fn expr(&mut self, nest: usize) -> Result<Read, DslError> {
        let mut l = self.term(nest)?;
        while let Some(op) = self.peek_op([Op::Add, Op::Sub]) {
            let op_tok = self.next();
            let r = self.term(nest)?;
            l = Self::binary(&op_tok, op, l, r)?;
        }
        Ok(l)
    }
    fn term(&mut self, nest: usize) -> Result<Read, DslError> {
        let mut l = self.factor(nest)?;
        while let Some(op) = self.peek_op([Op::Mul, Op::Div]) {
            let op_tok = self.next();
            let r = self.factor(nest)?;
            l = Self::binary(&op_tok, op, l, r)?;
        }
        Ok(l)
    }
    fn factor(&mut self, nest: usize) -> Result<Read, DslError> {
        let t = self.peek().clone();
        match t.kind {
            // Prefix minus words: `-`, and `--` as the printer writes `-(-(…))`.
            'w' if t.text.bytes().all(|b| b == b'-') => {
                self.next();
                Self::deeper(&t, nest + 1)?;
                let mut read = self.factor(nest + 1)?;
                for _ in 0..t.text.len() {
                    read = Self::neg(&t, read)?;
                }
                Ok(read)
            }
            '(' => {
                self.next();
                Self::deeper(&t, nest + 1)?;
                let inner = self.expr(nest + 1)?;
                let close = self.peek();
                match close.kind {
                    ')' => {
                        self.next();
                        Ok(inner)
                    }
                    ',' | 'e' => Err(t.error(
                        DslErrorKind::UnclosedParenthesis,
                        "Unclosed '(' — missing ')'",
                    )),
                    _ => Err(expected_operator(close)),
                }
            }
            'w' if op_of(&t.text).is_none() => {
                self.next();
                self.operand(&t)
            }
            _ => Err(expected_value(&t)),
        }
    }
    /// One word of an expression: a literal, `$name`, either with attached minus signs.
    fn operand(&self, t: &Token) -> Result<Read, DslError> {
        let dashes = t.text.len() - t.text.trim_start_matches('-').len();
        if dashes == t.text.len() {
            return Err(expected_value(t));
        }
        let mut read = self.atom(t, dashes)?;
        for _ in 0..dashes {
            read = Self::neg(t, read)?;
        }
        Ok(read)
    }
    fn atom(&self, t: &Token, start: usize) -> Result<Read, DslError> {
        let body = &t.text[start..];
        if let Some(op) = body.chars().skip(1).find(|c| OPERATORS.contains(c)) {
            let mut fixed = String::new();
            for (i, c) in t.text.char_indices() {
                if i > start && OPERATORS.contains(&c) {
                    fixed.push(' ');
                    fixed.push(c);
                    fixed.push(' ');
                } else {
                    fixed.push(c);
                }
            }
            return Err(t.error(
                DslErrorKind::UnspacedOperator,
                format!("Put spaces around '{op}' in an expression: {fixed}"),
            ));
        }
        if let Some(name) = body.strip_prefix('$') {
            Self::check_name(t, start, t.text.len())?;
            let Some(value) = self.env.get(name) else {
                return Err(t.error_at(
                    start,
                    t.text.len(),
                    DslErrorKind::UnknownVariable,
                    format!(
                        "Unknown variable '${name}' — a declaration can use only variables declared above it"
                    ),
                ));
            };
            return Ok(Read {
                expr: Expr::Var { name: name.into() },
                value,
                depth: 0,
            });
        }
        let lower = body.to_ascii_lowercase();
        let unit_lit = |unit: &str| {
            lower
                .strip_suffix(unit)
                .and_then(|n| decimal(n).map(|r| (canonical_decimal(n), r)))
        };
        let (unit, (text, r)) = if let Some(l) = unit_lit(PCT) {
            (Unit::Pct, l)
        } else if let Some(l) = unit_lit(WATTS) {
            (Unit::Watts, l)
        } else if let Some(r) = duration_seconds(&lower) {
            let text = r
                .as_ref()
                .map_or_else(|_| String::new(), |r| r.numer().to_string());
            (Unit::Seconds, (text, r))
        } else if let Some(r) = decimal(&lower) {
            (Unit::Number, (canonical_decimal(&lower), r))
        } else {
            return Err(expected_value(t));
        };
        let r = r.map_err(|e| t.error(arith_kind(e), e.message()))?;
        Ok(Read {
            expr: Expr::Lit { value: text, unit },
            value: Value { unit, r },
            depth: 0,
        })
    }
    /// The ends after `ramp` (the token `a`): today's `45-75%`, or the variable form.
    fn ramp(&mut self, a: &Token) -> Result<(PowerTarget, Token), DslError> {
        let r = self.next();
        let pt = if let Some((from, to)) = range(&r.text, PCT, true).filter(|_| r.kind == 'w') {
            PowerTarget::Ramp {
                from: Num::Lit(from),
                to: Num::Lit(to),
            }
        } else if r.kind == 'w'
            && let Some(pt) = self.pair(&r, true)?
        {
            pt
        } else {
            return Err(if r.kind == 'e' { a } else { &r }.error(
                DslErrorKind::MissingRampRange,
                "Expected a range after 'ramp', e.g. ramp 50-75%",
            ));
        };
        Ok((pt, r))
    }
    fn step(&mut self, t: &Token, label: Option<String>) -> Result<StepNode, DslError> {
        let mut end = self.end(t)?;
        let mut target = None;
        let mut cadence = None;
        let mut target_tok = t.clone();
        while self.peek().kind == 'w' {
            let a = self.next();
            let x = a.text.to_ascii_lowercase();
            let pt = if x == RAMP {
                let (pt, r) = self.ramp(&a)?;
                target_tok = r;
                pt
            } else if a.text.contains('$') {
                self.var_target(&a)?
            } else if let Some((lo, hi)) = range(&x, PCT, true) {
                if lo > hi {
                    return Err(a.error(
                        DslErrorKind::ReversedPowerRange,
                        "Range low end is above high end (use 'ramp 75-50%' for a descending ramp)",
                    ));
                }
                PowerTarget::Range {
                    lo: Num::Lit(lo),
                    hi: Num::Lit(hi),
                }
            } else if let Some((unit, value)) = TARGET_UNITS
                .iter()
                .find_map(|&(word, unit)| Some((unit, suffix(&x, word, unit.decimal())?)))
            {
                match unit {
                    TargetUnit::Pct => PowerTarget::PctFtp {
                        value: Num::Lit(value),
                    },
                    TargetUnit::Watts => PowerTarget::Watts {
                        value: Num::Lit(value),
                    },
                    TargetUnit::Bpm => PowerTarget::Hr { bpm: value },
                }
            } else if x == FREE {
                PowerTarget::Free
            } else if let Some((lo, hi)) =
                range(&x, RPM, false).or_else(|| suffix(&x, RPM, false).map(|n| (n, n)))
            {
                if cadence.is_some() {
                    return Err(a.error(DslErrorKind::DuplicateCadence, "Duplicate cadence"));
                }
                if lo > hi {
                    return Err(a.error(
                        DslErrorKind::ReversedCadenceRange,
                        "Cadence range low end is above high end",
                    ));
                }
                cadence = Some(Cadence { lo, hi });
                continue;
            } else if let Some(&(_, flag)) = RECOVERY_FLAGS.iter().find(|(word, _)| x == *word) {
                let StepEnd::HrRecovery { on_unreachable, .. } = &mut end else {
                    return Err(a.error(
                        DslErrorKind::RecoveryFlagNotApplicable,
                        format!("'{}' only applies to hr< recovery steps", a.text),
                    ));
                };
                *on_unreachable = flag;
                continue;
            } else if let Some(pt) = self.pair(&a, false)? {
                // `60%-80%`: refused by `pair` with the spelling to use.
                pt
            } else {
                return Err(unknown_word(&a));
            };
            if target.is_some() {
                return Err(if x == RAMP { &target_tok } else { &a }
                    .error(DslErrorKind::DuplicatePowerTarget, "Duplicate power target"));
            }
            if x != RAMP {
                target_tok = a;
            }
            target = Some(pt);
        }
        let target = target.ok_or_else(|| {
            t.error(
                DslErrorKind::MissingPowerTarget,
                "Missing power target (e.g. 120%, 250w, 50-75%, ramp 50-75%, 140bpm, free)",
            )
        })?;
        let pct = self
            .ftp
            .map_or(0.0, |ftp| vars::max_pct(&self.resolved(&target), ftp));
        if pct > 400.0 {
            return Err(target_tok.error(
                DslErrorKind::ImplausiblePower { pct },
                vars::implausible_message(pct),
            ));
        }
        Ok(StepNode {
            id: (self.ids)(),
            label,
            end,
            target,
            cadence,
        })
    }
}
/// Parse text using an explicit ID source; the crate has no global state.
/// Reuse a caller-owned source across documents for unique IDs, or reset it for
/// reproducible trees. Parsing errors may consume IDs; lexical errors consume none.
/// Error spans use JavaScript UTF-16 offsets. Repeat nesting is limited to
/// [`MAX_NESTING_DEPTH`]; overflowing numeric literals/durations are rejected.
///
/// The declarations come first (ADR-0008 §2.6); every use is checked against its declaration
/// with the use's span, so a parsed document always resolves ([`super::resolve_vars`]).
///
/// # Errors
/// Returns the first lexical/grammatical error or a Rust input-safety bound error.
pub fn parse_dsl(
    text: &str,
    ftp: f64,
    ids: &mut impl FnMut() -> String,
) -> Result<DslDoc, DslError> {
    parse_with_spans(text, Some(ftp), ids).map(|p| p.doc)
}
/// Where a declaration is in its text (UTF-16), for the unused-variable hint (ADR-0011 §2.8).
#[derive(Clone, Copy, Debug)]
pub(crate) struct DeclSpan {
    /// Its `$name` word.
    pub(crate) name: NodeSpan,
    /// What removing it deletes: from its `$name` to the end of the separator after it (its
    /// newline, `,` or `;`, with any comment before it), or to its last word at the end.
    pub(crate) line: NodeSpan,
}
/// What the parser read, with where it read it.
pub(crate) struct SpannedDoc {
    /// The document.
    pub(crate) doc: DslDoc,
    /// The head span of each node, in pre-order (ADR-0011 §2.3).
    pub(crate) spans: Vec<NodeSpan>,
    /// One per declaration of `doc.vars`, in order.
    pub(crate) decls: Vec<DeclSpan>,
}
/// [`parse_dsl`] with the head span of each node, in pre-order (ADR-0011 §2.3), and where each
/// declaration is: the one parser `parse_dsl`, [`super::parse_dsl_report`] and
/// [`super::node_spans`] run. With `ftp` `None` the implausible-power check, the one check
/// that depends on the FTP, is not made.
pub(crate) fn parse_with_spans(
    text: &str,
    ftp: Option<f64>,
    ids: &mut impl FnMut() -> String,
) -> Result<SpannedDoc, DslError> {
    let mut p = Parser {
        ids,
        tokens: lex(text)?,
        i: 0,
        ftp,
        decls: Vec::new(),
        env: Env::default(),
        spans: Vec::new(),
        decl_spans: Vec::new(),
    };
    let nodes = p.seq(None, 0)?;
    Ok(SpannedDoc {
        doc: DslDoc {
            vars: p.decls,
            nodes,
        },
        spans: p.spans,
        decls: p.decl_spans,
    })
}
// Math.round breaks ties towards positive infinity. Adding 0.5 first loses
// precision immediately below a half-integer (and for large integers).
fn js_round(n: f64) -> f64 {
    if n - n.floor() < 0.5 {
        n.floor()
    } else {
        n.ceil()
    }
}
pub(crate) fn fmt_whole(n: f64) -> String {
    (js_round(n) + 0.0).to_string()
}
pub(crate) fn fmt_num(n: f64) -> String {
    (js_round(n * 1000.0) / 1000.0 + 0.0).to_string()
}
/// Canonical h/m/s duration, rounded to whole seconds and clamped to zero.
#[must_use]
pub fn format_duration(s: f64) -> String {
    let s = js_round(s).max(0.0);
    if s <= 0.0 {
        return "0s".into();
    }
    let mut text = String::new();
    let mut rest = s;
    for (unit, scale) in DURATION_UNITS {
        let scale = f64::from(scale);
        let n = (rest / scale).floor();
        rest %= scale;
        if n > 0.0 {
            text.push_str(&n.to_string());
            text.push_str(unit);
        }
    }
    text
}
/// A label as quoted text that [`lex`] reads back as the same label: the lexer takes the
/// character after a `\` as itself, and a raw newline ends a label unterminated, so `\`, `"`
/// and the newline are written escaped and every other character as itself.
pub(crate) fn quote_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len() + 2);
    out.push('"');
    for c in label.chars() {
        if matches!(c, '\\' | '"' | '\n') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn num_text(n: &Num, lit: impl Fn(f64) -> String) -> String {
    match n {
        Num::Lit(v) => lit(*v),
        Num::Var { var } => format!("${var}"),
    }
}
/// Two % FTP ends: today's `lo-hi%` for two numbers, else each number with its own `%`.
fn pct_pair(a: &Num, b: &Num) -> String {
    if let (Num::Lit(a), Num::Lit(b)) = (a, b) {
        format!("{}-{}{PCT}", fmt_num(*a), fmt_num(*b))
    } else {
        let end = |n: &Num| num_text(n, |v| format!("{}{PCT}", fmt_num(v)));
        format!("{}-{}", end(a), end(b))
    }
}
/// A step's target as the DSL writes it (`120%`, `ramp auto-40%`).
pub(crate) fn print_target(t: &PowerTarget) -> String {
    match t {
        PowerTarget::PctFtp { value } => num_text(value, |v| {
            format!("{}{}", fmt_num(v), TargetUnit::Pct.word())
        }),
        PowerTarget::Watts { value } => num_text(value, |v| {
            format!("{}{}", fmt_whole(v), TargetUnit::Watts.word())
        }),
        PowerTarget::Range { lo, hi } => pct_pair(lo, hi),
        PowerTarget::Ramp { from, to } => format!("{RAMP} {}", pct_pair(from, to)),
        PowerTarget::AutoRamp { from, to } => {
            let end = |n: &Option<Num>| {
                n.as_ref().map_or_else(
                    || AUTO.to_owned(),
                    |n| num_text(n, |v| format!("{}{PCT}", fmt_num(v))),
                )
            };
            format!("{RAMP} {}-{}", end(from), end(to))
        }
        PowerTarget::Hr { bpm } => format!("{}{}", fmt_whole(*bpm), TargetUnit::Bpm.word()),
        PowerTarget::Free => FREE.into(),
    }
}
pub(crate) fn print_node(node: &WorkoutNode) -> String {
    let label = match node {
        WorkoutNode::Step(n) => &n.label,
        WorkoutNode::Repeat(n) => &n.label,
    };
    let label = label
        .as_ref()
        .map_or_else(String::new, |s| format!("{} ", quote_label(s)));
    match node {
        WorkoutNode::Repeat(n) => {
            let mut opts = Vec::new();
            if let Some(p) = &n.progression {
                for (unit, value) in PROGRESSION_UNITS
                    .iter()
                    .filter_map(|&(unit, kind)| Some((unit, per_rep(p, kind)?)))
                {
                    match value {
                        Some(Num::Lit(v)) => opts.push(format!(
                            "{}{}{unit}",
                            if *v >= 0.0 { "+" } else { "" },
                            fmt_num(*v)
                        )),
                        Some(Num::Var { var }) => opts.push(format!("+${var}")),
                        None => {}
                    }
                }
            }
            if n.skip_last_rest == Some(true) {
                opts.push(SKIP_LAST.into());
            }
            if let Some(u) = &n.until {
                let Trigger::HrAtLeast { bpm } = &u.trigger;
                opts.insert(0, format!("{HR_AT_LEAST}{}", num_text(bpm, fmt_whole)));
            }
            let options = if opts.is_empty() {
                String::new()
            } else {
                format!("[{}]", opts.join(", "))
            };
            let min = n.until.as_ref().map_or_else(String::new, |u| {
                format!("{}{RANGE_MARK}", num_text(&u.min, |c| c.to_string()))
            });
            let count = match &n.count {
                Num::Lit(c) => format!("{min}{c}{REPEAT_MARK}"),
                Num::Var { var } => format!("{min}${var} {REPEAT_MARK}"),
            };
            format!(
                "{label}{count}{options}({})",
                n.children
                    .iter()
                    .map(print_node)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        WorkoutNode::Step(n) => {
            let mut flag = String::new();
            let end = match &n.end {
                StepEnd::Time { s } => num_text(s, format_duration),
                StepEnd::Kj { kj } => format!("{}{KJ}", fmt_num(*kj)),
                StepEnd::Lap => LAP.into(),
                StepEnd::HrRecovery {
                    target_bpm,
                    min_s,
                    max_s,
                    on_unreachable,
                } => {
                    // The default policy, the table's first flag, is not written.
                    if let Some((word, _)) = RECOVERY_FLAGS
                        .iter()
                        .skip(1)
                        .find(|(_, policy)| policy == on_unreachable)
                    {
                        flag = format!(" {word}");
                    }
                    format!(
                        "{HR_BELOW}{} {}{RANGE_MARK}{}",
                        fmt_whole(*target_bpm),
                        num_text(min_s, format_duration),
                        num_text(max_s, format_duration)
                    )
                }
            };
            let target = print_target(&n.target);
            let cad = n.cadence.as_ref().map_or_else(String::new, |c| {
                if c.lo.partial_cmp(&c.hi) == Some(std::cmp::Ordering::Equal) {
                    format!(" {}{RPM}", c.lo + 0.0)
                } else {
                    format!(" {}-{}{RPM}", c.lo + 0.0, c.hi + 0.0)
                }
            });
            format!("{label}{end} {target}{cad}{flag}")
        }
    }
}
/// Canonical DSL: the declarations first, one per line (`$name = expr`, ADR-0008 §2.11), a
/// blank line, then one top-level item per line, nested items comma-separated. A workout
/// without declarations prints exactly as before variables existed.
/// Numeric values are rounded as in the TS printer; round trips require DSL-representable trees.
/// Canonical numeric parity covers finite rounded magnitudes below 1e21; see `docs/DSL.md`.
#[must_use]
pub fn print_dsl(vars: &[VarDecl], nodes: &[WorkoutNode]) -> String {
    let decls = vars
        .iter()
        .map(|d| format!("${} = {}", d.name, vars::print_expr(&d.expr)))
        .collect::<Vec<_>>()
        .join("\n");
    let blocks = nodes.iter().map(print_node).collect::<Vec<_>>().join("\n");
    match (decls.is_empty(), blocks.is_empty()) {
        (true, _) => blocks,
        (false, true) => decls,
        (false, false) => format!("{decls}\n\n{blocks}"),
    }
}
