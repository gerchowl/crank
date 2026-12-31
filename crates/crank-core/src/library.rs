//! The workout library (DESIGN §5.7, #110): crank's built-in workouts, parsed and checked at
//! start-up and read-only, then the rider's own, stored (`crank-store`'s `workout` table). One
//! library: `workouts_list`, `workout_get` and `ride_load` all read it.
//!
//! **The athlete (ADR-0009 §2.1.4).** Workouts are in % FTP and are compiled when read, at the
//! athlete snapshot the caller passes ([`CompileAt`]): the athlete model's current one for the
//! library and the editor's previews (labelled with its FTP, `CompiledView::ftp_w`), the ride's
//! frozen one for `ride_load`. Its FTP, HR max, resting HR and weight are used; an HR-bearing step
//! at an HR value that is not measured carries a warning naming it. A stored tree's own `ftp`
//! (`workout.ftp_at_creation`) is informative only.
use crate::dto::{CompiledView, NodeSpan, WorkoutDetail, WorkoutDraft, WorkoutSummary};
use crate::error::{ApiError, ErrorCode};
use crank_domain::athlete::AthleteSnapshot;
use crank_domain::workout::{
    CompileOptions, CompiledWorkout, Severity, Workout, compile_workout, node_spans, parse_dsl,
    print_dsl,
};
use crank_store::{Store, StoredWorkout, WorkoutTreeJson};
use std::time::{SystemTime, UNIX_EPOCH};

/// The longest workout name, in characters, once trimmed.
pub(crate) const WORKOUT_NAME_MAX: usize = 120;
/// The name a new workout starts with.
const NEW_NAME: &str = "New workout";
/// Every built-in id starts with it, and no stored id does: a stored id is `workout-<hex>`.
const BUILTIN_PREFIX: &str = "builtin-";

/// `(id, name, dsl)`.
const BUILTIN: [(&str, &str, &str); 3] = [
    (
        "builtin-sensor-check",
        "Sensor check (3 min)",
        "\"Warm-up\" 1m 50%, \"Work\" 1m 80%, \"Cool-down\" 1m 40%",
    ),
    (
        "builtin-endurance-45",
        "Endurance 45",
        "\"Warm-up\" 5m ramp 40-60%, \"Endurance\" 35m 65%, \"Cool-down\" 5m ramp 60-40%",
    ),
    (
        "builtin-sweet-spot-2x10",
        "Sweet spot 2x10",
        "\"Warm-up\" 10m ramp 45-70%, 2x(\"Sweet spot\" 10m 90%, \"Rest\" 5m 55%), \"Cool-down\" 5m ramp 60-40%",
    ),
];

/// The FTP of a snapshot, W. FTP always resolves: it has a prior that needs no age
/// (ADR-0009 §2.1.2), so an unset FTP is a bug, never a silent default.
pub(crate) fn snapshot_ftp(snapshot: &AthleteSnapshot) -> Result<f64, ApiError> {
    snapshot
        .ftp
        .map(|f| f.value)
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "the athlete model has no FTP"))
}

/// What a workout is compiled at: one athlete snapshot's FTP and compile options (HR max,
/// resting HR and weight, with how each HR value was obtained; ADR-0009 §2.1.4).
pub(crate) struct CompileAt {
    /// The snapshot's FTP, W, which replaces the workout's own.
    pub(crate) ftp: f64,
    options: CompileOptions,
}
impl CompileAt {
    /// The compile inputs of `snapshot`.
    ///
    /// # Errors
    /// `Internal` for a snapshot without FTP.
    pub(crate) fn of(snapshot: &AthleteSnapshot) -> Result<Self, ApiError> {
        Ok(Self {
            ftp: snapshot_ftp(snapshot)?,
            options: snapshot.compile_options(),
        })
    }
}

/// A library entry, compiled at one FTP: `workout.ftp` is the FTP it was compiled at.
#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) workout: Workout,
    pub(crate) compiled: CompiledWorkout,
    pub(crate) builtin: bool,
}
impl Entry {
    /// Compile `workout` at `at`: its FTP replaces the workout's own.
    ///
    /// # Errors
    /// [`crank_domain::workout::CompileError`] as `InvalidInput`.
    pub(crate) fn at(
        mut workout: Workout,
        at: &CompileAt,
        builtin: bool,
    ) -> Result<Self, ApiError> {
        workout.ftp = at.ftp;
        let compiled = compile_workout(&workout, &at.options)?;
        Ok(Self {
            workout,
            compiled,
            builtin,
        })
    }
    fn summary(&self) -> WorkoutSummary {
        WorkoutSummary {
            id: self.workout.id.clone(),
            name: self.workout.name.clone(),
            total_s: Some(self.compiled.total_s),
            tss: Some(self.compiled.tss),
            ftp: self.workout.ftp,
            builtin: self.builtin,
            error: None,
        }
    }
}

/// The first error-severity issue of a compiled workout, as the refusal `ride_load` and
/// `workout_save` answer with.
pub(crate) fn refuse_errors(compiled: &CompiledWorkout) -> Result<(), ApiError> {
    match compiled
        .issues
        .iter()
        .find(|i| i.severity == Severity::Error)
    {
        Some(issue) => Err(ApiError::new(
            ErrorCode::InvalidInput,
            issue.message.clone(),
        )),
        None => Ok(()),
    }
}

/// A stored workout, compiled at `at`. A stored tree that no longer compiles (only a newer,
/// stricter domain can make one: saving refuses it) is a store failure, as a row that does not
/// parse.
fn stored(s: &StoredWorkout, at: &CompileAt) -> Result<Entry, ApiError> {
    let workout = s.tree.workout().clone();
    let id = workout.id.clone();
    Entry::at(workout, at, false).map_err(|e| {
        ApiError::new(
            ErrorCode::Storage,
            format!("stored workout {id:?} does not compile: {}", e.message),
        )
    })
}

/// The athlete with nothing set (ADR-0009 §2.1.2): the priors, and no age, so HR max and resting
/// HR are their compile fallbacks. The built-ins are parsed and checked at it once, at start-up.
/// Their steps are in % FTP, so the tree does not depend on it; every read compiles them again
/// at the caller's snapshot.
fn reference() -> Result<CompileAt, ApiError> {
    CompileAt::of(&AthleteSnapshot::resolve(&[], None))
}

/// The built-ins, parsed; the rider's workouts are read from the store on each call.
pub(crate) struct Library(Vec<Workout>);
impl Library {
    /// Parse every built-in, and check that it compiles without an error-severity issue at the
    /// priors ([`reference`]).
    pub(crate) fn builtin() -> Result<Self, ApiError> {
        let at = reference()?;
        let ftp = at.ftp;
        let internal = |id: &str, e: String| {
            ApiError::new(ErrorCode::Internal, format!("built-in workout {id}: {e}"))
        };
        BUILTIN
            .iter()
            .map(|(id, name, dsl)| {
                let mut n = 0_u32;
                let mut ids = || {
                    n += 1;
                    format!("{id}-n{n}")
                };
                let doc = parse_dsl(dsl, ftp, &mut ids).map_err(|e| internal(id, e.message))?;
                let workout = Workout {
                    id: (*id).into(),
                    name: (*name).into(),
                    ftp,
                    nodes: doc.nodes,
                    vars: doc.vars,
                };
                let checked =
                    Entry::at(workout.clone(), &at, true).map_err(|e| internal(id, e.message))?;
                refuse_errors(&checked.compiled).map_err(|e| internal(id, e.message))?;
                Ok(workout)
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }
    fn is_builtin(id: &str) -> bool {
        id.starts_with(BUILTIN_PREFIX)
    }
    /// The entry for `id` compiled at `at`: a built-in, else the rider's.
    ///
    /// # Errors
    /// `NotFound`; `Storage` for a stored row that does not read or compile; `InvalidInput`
    /// for a built-in that does not compile at `at`.
    pub(crate) fn get(&self, store: &Store, id: &str, at: &CompileAt) -> Result<Entry, ApiError> {
        let not_found = || ApiError::new(ErrorCode::NotFound, format!("no workout {id:?}"));
        if Self::is_builtin(id) {
            let workout = self.0.iter().find(|w| w.id == id).ok_or_else(not_found)?;
            return Entry::at(workout.clone(), at, true);
        }
        store
            .workout(id)?
            .map_or_else(|| Err(not_found()), |s| stored(&s, at))
    }
    /// The built-ins in their order, then the rider's workouts in the order first saved, each
    /// compiled at `at`. A stored workout that does not compile is a row with its reason
    /// (`WorkoutSummary::error`), never a failure of the whole list (#793).
    ///
    /// # Errors
    /// `Storage` when the store fails or a row does not read (an error row for that too is
    /// #795); `InvalidInput` for a built-in that does not compile at `at`.
    pub(crate) fn summaries(
        &self,
        store: &Store,
        at: &CompileAt,
    ) -> Result<Vec<WorkoutSummary>, ApiError> {
        let mut out = Vec::new();
        for w in &self.0 {
            out.push(Entry::at(w.clone(), at, true)?.summary());
        }
        for s in store.workouts()? {
            out.push(match stored(&s, at) {
                Ok(e) => e.summary(),
                Err(e) => {
                    let w = s.tree.workout();
                    WorkoutSummary {
                        id: w.id.clone(),
                        name: w.name.clone(),
                        total_s: None,
                        tss: None,
                        ftp: at.ftp,
                        builtin: false,
                        error: Some(e.message),
                    }
                }
            });
        }
        Ok(out)
    }
    /// One workout with its canonical text, the head span of each node in that text (ADR-0011
    /// §2.3) and its compiled view, at `at`.
    ///
    /// The spans never fail the load: a tree that compiles can print to a text that does not
    /// read back, because printing rounds to what the DSL writes (docs/DSL.md, "round trips
    /// require DSL-representable trees"; a 0.4 s step prints `0s`, which the parser refuses).
    /// Such a workout is answered with no spans and a WARN log naming it, the parser's error
    /// kind and its offset: the editor then places no issue on a block, and the ride still loads.
    ///
    /// # Errors
    /// As [`Library::get`]; `Internal` if a block index or a span exceeds `u32`.
    pub(crate) fn detail(
        &self,
        store: &Store,
        id: &str,
        at: &CompileAt,
    ) -> Result<WorkoutDetail, ApiError> {
        let e = self.get(store, id, at)?;
        let dsl = print_dsl(&e.workout.vars, &e.workout.nodes);
        let spans = match node_spans(&dsl) {
            Ok(spans) => NodeSpan::all(&spans)?,
            Err(err) => {
                tracing::warn!(
                    workout = %id,
                    kind = ?err.kind,
                    offset = err.offset,
                    "the workout's printed text does not read back: answered without spans"
                );
                Vec::new()
            }
        };
        Ok(WorkoutDetail {
            spans,
            dsl,
            compiled: CompiledView::new(&e.compiled, at.ftp, &e.workout.vars)?,
            workout: e.workout,
            builtin: e.builtin,
        })
    }
    /// The draft a new workout starts from: no steps, at `ftp` (the athlete model's current FTP).
    pub(crate) fn new_draft(ftp: f64) -> WorkoutDraft {
        WorkoutDraft {
            name: NEW_NAME.into(),
            ftp,
            nodes: Vec::new(),
            vars: Vec::new(),
        }
    }
    /// Store `draft` as the rider's workout `id` (an update), or as a new one when `id` is
    /// `None`; answers the stored id. The name is trimmed. The draft's own `ftp` is stored as
    /// the informative `ftp_at_creation`, so the tree is checked at it, and again at `at`'s FTP,
    /// the athlete model's current one (the editor previewed it there and `ride_load` compiles it
    /// at the model's FTP too); both checks use `at`'s HR references, so an `hr<` target outside
    /// a measured HR max or resting HR is refused (ADR-0009 §2.1.4).
    ///
    /// # Errors
    /// `InvalidInput` for a blank or too long name, a built-in id, a tree that does not
    /// compile, or an error-severity issue (its message); `NotFound` for
    /// an id that is no stored workout; `Storage` when the store fails.
    pub(crate) fn save(
        store: &Store,
        id: Option<&str>,
        draft: WorkoutDraft,
        at: &CompileAt,
        now: i64,
    ) -> Result<String, ApiError> {
        let name = draft.name.trim();
        if name.is_empty() {
            return Err(ApiError::new(
                ErrorCode::InvalidInput,
                "a workout needs a name",
            ));
        }
        if name.chars().count() > WORKOUT_NAME_MAX {
            return Err(ApiError::new(
                ErrorCode::InvalidInput,
                format!("a workout name is at most {WORKOUT_NAME_MAX} characters"),
            ));
        }
        if let Some(id) = id.filter(|id| Self::is_builtin(id)) {
            return Err(Self::read_only(id));
        }
        let workout = Workout {
            id: id.map_or_else(new_id, str::to_owned),
            name: name.into(),
            ftp: draft.ftp,
            nodes: draft.nodes,
            vars: draft.vars,
        };
        // At its own FTP (stored, so it must be one: positive and finite), then at the model's.
        refuse_errors(&compile_workout(&workout, &at.options)?)?;
        refuse_errors(&Entry::at(workout.clone(), at, false)?.compiled)?;
        let dsl = print_dsl(&workout.vars, &workout.nodes);
        let tree = WorkoutTreeJson::new(&workout)?;
        let saved = workout.id;
        if id.is_some() {
            if !store.update_workout(tree, dsl)? {
                return Err(ApiError::new(
                    ErrorCode::NotFound,
                    format!("no workout {saved:?}"),
                ));
            }
        } else {
            store.insert_workout(tree, dsl, now)?;
        }
        Ok(saved)
    }
    /// Delete the rider's workout `id`.
    ///
    /// # Errors
    /// `InvalidInput` for a built-in id; `NotFound` for an id that is no stored workout;
    /// `Storage` when the store fails.
    pub(crate) fn delete(store: &Store, id: &str) -> Result<(), ApiError> {
        if Self::is_builtin(id) {
            return Err(Self::read_only(id));
        }
        if store.delete_workout(id)? {
            Ok(())
        } else {
            Err(ApiError::new(
                ErrorCode::NotFound,
                format!("no workout {id:?}"),
            ))
        }
    }
    fn read_only(id: &str) -> ApiError {
        ApiError::new(
            ErrorCode::InvalidInput,
            format!("workout {id:?} is built in and read-only: duplicate it to change it"),
        )
    }
}

/// A fresh stored-workout id, `workout-<hex nanoseconds>` as ride ids are; the store refuses a
/// taken one rather than overwrite it.
fn new_id() -> String {
    format!(
        "workout-{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )
}
