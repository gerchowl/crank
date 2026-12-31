//! What the workout text editor shows about a text, from the parser's own answer (ADR-0011
//! §2.3): the head span of each node, for placing compile issues on their block.
use super::dsl::parse_with_spans;
use super::{DslError, VarDecl, WorkoutNode};

/// The UTF-16 span of a node's head in the text it was parsed from: a step from its end token
/// to its last attribute (its label excluded); a repeat its count and options (`3x[+5w]`,
/// `$n x`, `3..10x[hr>=170, !last]`, `$lo..$hi x[hr>=$hrv]`), not its body (ADR-0011 §2.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeSpan {
    /// UTF-16 offset of the head's first character, as in JavaScript strings.
    pub offset: usize,
    /// Its UTF-16 length.
    pub length: usize,
}

/// The editor's reading of a text (ADR-0011 §2.3): the parse with the spans of its nodes, or
/// the first error (§2.4: the parser stays fail-fast).
#[derive(Clone, Debug, PartialEq)]
pub enum DslReport {
    /// The text parses.
    Parsed {
        /// The workout tree, as [`super::parse_dsl`] gives it.
        nodes: Vec<WorkoutNode>,
        /// The declarations, in order (ADR-0008 §2.6).
        vars: Vec<VarDecl>,
        /// The head span of each node, in pre-order of `nodes` (one per node).
        spans: Vec<NodeSpan>,
    },
    /// The text does not parse.
    Invalid {
        /// The first error in the text, as [`super::parse_dsl`] reports it.
        error: DslError,
    },
}

/// Parse `text` for the editor: [`super::parse_dsl`]'s answer, with ids from `ids` and the
/// implausible-power check at `ftp`, plus the head span of every node (ADR-0011 §2.3).
#[must_use]
pub fn parse_dsl_report(text: &str, ftp: f64, ids: &mut impl FnMut() -> String) -> DslReport {
    match parse_with_spans(text, Some(ftp), ids) {
        Ok((doc, spans)) => DslReport::Parsed {
            nodes: doc.nodes,
            vars: doc.vars,
            spans,
        },
        Err(error) => DslReport::Invalid { error },
    }
}

/// The head spans of `text`'s nodes, in pre-order, as [`parse_dsl_report`] gives them, for a
/// text printed from a stored tree (`print_dsl`), whose spans `workout_get` answers beside it
/// (ADR-0011 §2.3). A node's position does not depend on the FTP, so the text is read without
/// the implausible-power check: a stored tree is not refused here for a target the athlete's
/// FTP has since made implausible (the editor's own parse at that FTP still reports it).
///
/// # Errors
/// The first error of a text that is not a workout at any FTP; a printed tree always reads
/// back (docs/DSL.md, "Canonical printing").
pub fn node_spans(text: &str) -> Result<Vec<NodeSpan>, DslError> {
    parse_with_spans(text, None, &mut String::new).map(|(_, spans)| spans)
}
