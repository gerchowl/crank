//! Workout DSL contract and parsing; see ADR-0001 §3–4 and `docs/DSL.md`.
pub(crate) mod dsl;
mod model;
pub use dsl::{
    MAX_NESTING_DEPTH, format_duration, parse_dsl, parse_duration_word, print_dsl, vocab,
};
mod lint;
pub use lint::{
    DslEdit, DslFix, DslHint, DslHintKind, DslReport, FixedText, MAX_FIX_CHECKS, MAX_FIX_TEXT,
    MAX_HINT_FIXES, NodeSpan, node_spans, parse_dsl_report,
};
pub use model::*;
mod compile;
mod compiled;
pub use compile::{
    LAP_EXPECTED_S, LAP_RANGE_S, TRAINER_MAX_W, TRIGGER_HOLD_S, WORK_THRESHOLD_PCT,
    compile_workout, hr_steady, is_work_step, normalized_power, power_zone, target_pct,
    target_watts,
};
pub use compiled::*;
mod tree;
pub mod until;
mod vars;
pub use tree::{TreeError, find_node, re_id};
pub use vars::{
    DslDoc, Expr, MAX_EXPRESSION_DEPTH, MAX_VARIABLE_NAME, MAX_VARIABLES, Num, Op, ResolveError,
    Unit, VarDecl, VarValue, inline_var, print_expr, resolve_vars, var_values,
};
