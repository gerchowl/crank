//! The Tauri commands: one thin wrapper per `crank-core` facade method (ADR-0001 §4).
//! They hold no logic; the window label of the caller is the only thing added, and
//! [`ApiError`] is the only error that crosses. Each answer passes [`logged`]: the page shows
//! rider copy chosen by the code (DESIGN §5.10), so a refusal's message is kept here, in the log.
use crate::logging::Logging;
use crank_core::{
    ApiError, AthleteModel, CompiledView, Core, CoreInfo, DeviceLinkInfo, DeviceRole, DslParse,
    DslTree, ErrorCode, FrameSink, HistoryEntry, LinkFrame, LinkIntent, LinkSink, LinksId,
    RideAnalysisView, RidePlan, RideRecord, RideStatusView, ScannedDevice, SinkClosed, UiChannelId,
    UiFrame, UiSink, VarDecl, Workout, WorkoutDetail, WorkoutDraft, WorkoutNode, WorkoutSummary,
};
use crank_engine::{
    IntensityStep, MetricId, StreamFrame, StreamId, StreamSnapshot, SubId, SubscribeOpts,
};
use tauri::{State, ipc::Channel};

/// A refused command, logged with its name, code and message (ADR-0001 §7, amendment #829),
/// then answered unchanged. The page never shows the message (DESIGN §5.10, `invalid_input`
/// excepted), so this record is where it is kept; a bug report keeps the event, `api_command`
/// and `code`, never the message (ADR-0003 §2.3). Refusals the rider or a race causes (`invalid_input`,
/// `not_found`, `conflict`) are INFO, every other code WARN.
fn logged<T>(command: &'static str, answer: Result<T, ApiError>) -> Result<T, ApiError> {
    if let Err(e) = &answer {
        let code = e.code.as_str();
        match e.code {
            ErrorCode::InvalidInput | ErrorCode::NotFound | ErrorCode::Conflict => {
                tracing::info!(api_command = command, code, error = %e.message, "command refused");
            }
            _ => tracing::warn!(api_command = command, code, error = %e.message, "command refused"),
        }
    }
    answer
}

/// Frames go to the window's IPC channel; a failed send ends the stream.
struct ChannelSink(Channel<StreamFrame>);
impl FrameSink for ChannelSink {
    fn send(&self, frame: StreamFrame) -> Result<(), SinkClosed> {
        self.0.send(frame).map_err(|_| SinkClosed)
    }
}

/// Link frames go to the window's IPC channel; a failed send drops it.
struct LinkChannelSink(Channel<LinkFrame>);
impl LinkSink for LinkChannelSink {
    fn send(&self, frame: LinkFrame) -> Result<(), SinkClosed> {
        self.0.send(frame).map_err(|_| SinkClosed)
    }
}

/// Snapshot frames go to the window's IPC channel; a failed send closes it.
struct UiChannelSink(Channel<UiFrame>);
impl UiSink for UiChannelSink {
    fn send(&self, frame: UiFrame) -> Result<(), SinkClosed> {
        self.0.send(frame).map_err(|_| SinkClosed)
    }
}

/// Versions and mode of the core.
///
/// # Errors
/// As [`Core::core_ready`].
#[tauri::command]
#[specta::specta]
pub async fn core_ready(core: State<'_, Core>) -> Result<CoreInfo, ApiError> {
    logged("core_ready", core.core_ready().await)
}

/// Scan for trainers and straps.
///
/// # Errors
/// As [`Core::devices_scan`].
#[tauri::command]
#[specta::specta]
pub async fn devices_scan(
    core: State<'_, Core>,
    for_ms: Option<u32>,
) -> Result<Vec<ScannedDevice>, ApiError> {
    logged("devices_scan", core.devices_scan(for_ms).await)
}

/// Pair a device in a role; answers nothing: the pairing shows in the snapshot channel's
/// next frame, as `devices.<role>.paired` (ADR-0001 §4.3.8).
///
/// # Errors
/// As [`Core::device_pair`].
#[tauri::command]
#[specta::specta]
pub async fn device_pair(
    core: State<'_, Core>,
    id: String,
    role: DeviceRole,
) -> Result<(), ApiError> {
    logged("device_pair", core.device_pair(id, role).await.map(drop))
}

/// Forget the pairing of a role.
///
/// # Errors
/// As [`Core::device_forget`].
#[tauri::command]
#[specta::specta]
pub async fn device_forget(core: State<'_, Core>, role: DeviceRole) -> Result<(), ApiError> {
    logged("device_forget", core.device_forget(role).await)
}

/// Pairings and live links.
///
/// # Errors
/// As [`Core::device_links`].
#[tauri::command]
#[specta::specta]
pub async fn device_links(core: State<'_, Core>) -> Result<Vec<DeviceLinkInfo>, ApiError> {
    logged("device_links", core.device_links().await)
}

/// The rider's likely next step, for the link keeper; answers nothing: the effect shows in
/// the link channel's next frame.
///
/// # Errors
/// As [`Core::links_intent`].
#[tauri::command]
#[specta::specta]
pub async fn links_intent(core: State<'_, Core>, intent: LinkIntent) -> Result<(), ApiError> {
    logged("links_intent", core.links_intent(intent).await)
}

/// Open the calling window's link channel.
///
/// # Errors
/// As [`Core::links_open`].
#[tauri::command]
#[specta::specta]
pub async fn links_open<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    channel: Channel<LinkFrame>,
) -> Result<LinksId, ApiError> {
    logged(
        "links_open",
        core.links_open(Some(window.label().to_owned()), LinkChannelSink(channel))
            .await,
    )
}

/// The window applied frame `seq` of its link channel.
///
/// # Errors
/// As [`Core::links_ack`].
#[tauri::command]
#[specta::specta]
pub async fn links_ack<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    id: LinksId,
    seq: u32,
) -> Result<(), ApiError> {
    logged(
        "links_ack",
        core.links_ack(Some(window.label()), id, seq).await,
    )
}

/// Open the calling window's snapshot channel (ADR-0001 §4.3), closing its older ones.
///
/// # Errors
/// As [`Core::ui_open`].
#[tauri::command]
#[specta::specta]
pub async fn ui_open<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    channel: Channel<UiFrame>,
) -> Result<UiChannelId, ApiError> {
    logged(
        "ui_open",
        core.ui_open(Some(window.label().to_owned()), UiChannelSink(channel))
            .await,
    )
}

/// The window applied frame `seq` of its snapshot channel.
///
/// # Errors
/// As [`Core::ui_ack`].
#[tauri::command]
#[specta::specta]
pub async fn ui_ack<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    channel: UiChannelId,
    seq: u32,
) -> Result<(), ApiError> {
    logged(
        "ui_ack",
        core.ui_ack(Some(window.label()), channel, seq).await,
    )
}

/// The workout library.
///
/// # Errors
/// As [`Core::workouts_list`].
#[tauri::command]
#[specta::specta]
pub async fn workouts_list(core: State<'_, Core>) -> Result<Vec<WorkoutSummary>, ApiError> {
    logged("workouts_list", core.workouts_list().await)
}

/// One workout with its compiled view.
///
/// # Errors
/// As [`Core::workout_get`].
#[tauri::command]
#[specta::specta]
pub async fn workout_get(core: State<'_, Core>, id: String) -> Result<WorkoutDetail, ApiError> {
    logged("workout_get", core.workout_get(id).await)
}

/// The draft a new workout starts from.
///
/// # Errors
/// As [`Core::workout_new`].
#[tauri::command]
#[specta::specta]
pub async fn workout_new(core: State<'_, Core>) -> Result<WorkoutDraft, ApiError> {
    logged("workout_new", core.workout_new().await)
}

/// Save a workout to the library: update `id`, or store a new one for `None`; answers its id.
///
/// # Errors
/// As [`Core::workout_save`].
#[tauri::command]
#[specta::specta]
pub async fn workout_save(
    core: State<'_, Core>,
    id: Option<String>,
    draft: WorkoutDraft,
) -> Result<String, ApiError> {
    logged("workout_save", core.workout_save(id, draft).await)
}

/// Delete one of the rider's workouts.
///
/// # Errors
/// As [`Core::workout_delete`].
#[tauri::command]
#[specta::specta]
pub async fn workout_delete(core: State<'_, Core>, id: String) -> Result<(), ApiError> {
    logged("workout_delete", core.workout_delete(id).await)
}

/// Parse workout DSL text for the editor.
///
/// # Errors
/// As [`Core::parse_dsl`].
#[tauri::command]
#[specta::specta]
pub async fn parse_dsl(
    core: State<'_, Core>,
    text: String,
    ftp: f64,
) -> Result<DslParse, ApiError> {
    logged("parse_dsl", core.parse_dsl(text, ftp).await)
}

/// The canonical DSL text of a workout tree and its declarations.
///
/// # Errors
/// As [`Core::print_dsl`].
#[tauri::command]
#[specta::specta]
pub async fn print_dsl(
    core: State<'_, Core>,
    vars: Vec<VarDecl>,
    nodes: Vec<WorkoutNode>,
) -> Result<String, ApiError> {
    logged("print_dsl", core.print_dsl(vars, nodes).await)
}

/// The editor's Inline: the tree and declarations with one variable inlined.
///
/// # Errors
/// As [`Core::inline_var`].
#[tauri::command]
#[specta::specta]
pub async fn inline_var(
    core: State<'_, Core>,
    vars: Vec<VarDecl>,
    nodes: Vec<WorkoutNode>,
    name: String,
    ftp: f64,
) -> Result<DslTree, ApiError> {
    logged("inline_var", core.inline_var(vars, nodes, name, ftp).await)
}

/// Compile a workout draft to its timeline and summary.
///
/// # Errors
/// As [`Core::compile_workout`].
#[tauri::command]
#[specta::specta]
pub async fn compile_workout(
    core: State<'_, Core>,
    workout: Workout,
) -> Result<CompiledView, ApiError> {
    logged("compile_workout", core.compile_workout(workout).await)
}

/// The athlete model: each parameter's current value and the open proposals.
///
/// # Errors
/// As [`Core::athlete_model`].
#[tauri::command]
#[specta::specta]
pub async fn athlete_model(core: State<'_, Core>) -> Result<AthleteModel, ApiError> {
    logged("athlete_model", core.athlete_model().await)
}

/// Set a parameter to a typed-in value (`sd` by default 20 % of it); answers nothing: the
/// model is read again with `athlete_model`.
///
/// # Errors
/// As [`Core::athlete_set`].
#[tauri::command]
#[specta::specta]
pub async fn athlete_set(
    core: State<'_, Core>,
    param: String,
    value: f64,
    sd: Option<f64>,
) -> Result<(), ApiError> {
    logged("athlete_set", core.athlete_set(param, value, sd).await)
}

/// A parameter's history, newest first.
///
/// # Errors
/// As [`Core::athlete_history`].
#[tauri::command]
#[specta::specta]
pub async fn athlete_history(
    core: State<'_, Core>,
    param: String,
) -> Result<Vec<HistoryEntry>, ApiError> {
    logged("athlete_history", core.athlete_history(param).await)
}

/// "Use this value": append a copy of an earlier value row.
///
/// # Errors
/// As [`Core::athlete_revert`].
#[tauri::command]
#[specta::specta]
pub async fn athlete_revert(core: State<'_, Core>, estimate_id: u32) -> Result<(), ApiError> {
    logged("athlete_revert", core.athlete_revert(estimate_id).await)
}

/// Clear a parameter back to its prior, or to unset when it has none.
///
/// # Errors
/// As [`Core::athlete_clear`].
#[tauri::command]
#[specta::specta]
pub async fn athlete_clear(core: State<'_, Core>, param: String) -> Result<(), ApiError> {
    logged("athlete_clear", core.athlete_clear(param).await)
}

/// Load a workout, or a free ride for `None`; answers the ride's id, for logs and tests.
/// What is drawn comes from the snapshot channel: `ride.workout_id`, and the strap's link in
/// `devices.strap` (ADR-0001 §4.3.8).
///
/// # Errors
/// As [`Core::ride_load`].
#[tauri::command]
#[specta::specta]
pub async fn ride_load(
    core: State<'_, Core>,
    workout_id: Option<String>,
) -> Result<String, ApiError> {
    logged(
        "ride_load",
        core.ride_load(workout_id)
            .await
            .map(|loaded| loaded.ride_id),
    )
}

/// Start the loaded ride.
///
/// # Errors
/// As [`Core::ride_start`].
#[tauri::command]
#[specta::specta]
pub async fn ride_start(core: State<'_, Core>) -> Result<(), ApiError> {
    logged("ride_start", core.ride_start().await)
}

/// Pause the ride.
///
/// # Errors
/// As [`Core::ride_pause`].
#[tauri::command]
#[specta::specta]
pub async fn ride_pause(core: State<'_, Core>) -> Result<(), ApiError> {
    logged("ride_pause", core.ride_pause().await)
}

/// Resume a paused ride.
///
/// # Errors
/// As [`Core::ride_resume`].
#[tauri::command]
#[specta::specta]
pub async fn ride_resume(core: State<'_, Core>) -> Result<(), ApiError> {
    logged("ride_resume", core.ride_resume().await)
}

/// Skip to the next block.
///
/// # Errors
/// As [`Core::ride_skip`].
#[tauri::command]
#[specta::specta]
pub async fn ride_skip(core: State<'_, Core>) -> Result<(), ApiError> {
    logged("ride_skip", core.ride_skip().await)
}

/// One press of the rider's ERG intensity − / + (DESIGN §5.2).
///
/// # Errors
/// As [`Core::ride_intensity`].
#[tauri::command]
#[specta::specta]
pub async fn ride_intensity(core: State<'_, Core>, step: IntensityStep) -> Result<(), ApiError> {
    logged("ride_intensity", core.ride_intensity(step).await)
}

/// Test hook of the `e2e` build only (#668): the simulated trainer or strap loses its link
/// now for `down_ms` milliseconds, then reconnects, so the e2e walk can show the loss and
/// the reconnect from the real core. Not in the production registry ([`crate::bindings`])
/// nor in the exported bindings: the e2e spec invokes it by name.
///
/// # Errors
/// As [`Core::sim_fault`].
#[cfg(feature = "e2e")]
#[tauri::command]
#[specta::specta]
pub async fn sim_fault(
    core: State<'_, Core>,
    role: DeviceRole,
    down_ms: u32,
) -> Result<(), ApiError> {
    logged(
        "sim_fault",
        core.sim_fault(role, std::time::Duration::from_millis(u64::from(down_ms)))
            .await,
    )
}

/// Test hook (#681): from the simulated trainer's or strap's next connect on, finding it takes
/// `resolve_ms`, its GATT connect `gatt_ms` and the trainer's handshake `handshake_ms`, and
/// with `advertising` false it is not found. Registered only in the `e2e` build, as
/// [`sim_fault`] is: never in a production build nor in the exported bindings.
///
/// # Errors
/// As [`Core::sim_latency`].
#[cfg(feature = "e2e")]
#[tauri::command]
#[specta::specta]
pub async fn sim_latency(
    core: State<'_, Core>,
    role: DeviceRole,
    resolve_ms: u32,
    gatt_ms: u32,
    handshake_ms: u32,
    advertising: bool,
) -> Result<(), ApiError> {
    let ms = |v: u32| std::time::Duration::from_millis(u64::from(v));
    let latency = crank_devices::sim::SimLatency {
        resolve: ms(resolve_ms),
        gatt: ms(gatt_ms),
        handshake: ms(handshake_ms),
        never_answers: false,
        not_advertising: !advertising,
    };
    logged("sim_latency", core.sim_latency(role, latency).await)
}

/// End the ride, or unload an unstarted one; answers nothing: the end shows in the snapshot
/// channel's next frame, as `ride.ended` (`forced` when the core had to end it because the
/// engine could not), and an unload as `ride: null` (ADR-0001 §4.3.8).
///
/// # Errors
/// As [`Core::ride_end`].
#[tauri::command]
#[specta::specta]
pub async fn ride_end(core: State<'_, Core>, logging: State<'_, Logging>) -> Result<(), ApiError> {
    let ended = logged("ride_end", core.ride_end().await.map(drop));
    // The ride's records reach the disk now, not only at quit (ADR-0001 §7.1). Not awaited:
    // a stalled disk must not hold up the ride's end (vigil waits up to 5 s).
    drop(logging.flush_in_background());
    ended
}

/// The ride's state.
///
/// # Errors
/// As [`Core::ride_status`].
#[tauri::command]
#[specta::specta]
pub async fn ride_status(core: State<'_, Core>) -> Result<RideStatusView, ApiError> {
    logged("ride_status", core.ride_status().await)
}

/// The workout a loaded ride runs, as loaded: what the ride screen draws.
///
/// # Errors
/// As [`Core::ride_plan`].
#[tauri::command]
#[specta::specta]
pub async fn ride_plan(core: State<'_, Core>, ride_id: String) -> Result<RidePlan, ApiError> {
    logged("ride_plan", core.ride_plan(ride_id).await)
}

/// Open the calling window's multiplexed stream on the loaded ride.
///
/// # Errors
/// As [`Core::open_stream`].
#[tauri::command]
#[specta::specta]
pub async fn open_stream<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    channel: Channel<StreamFrame>,
) -> Result<StreamId, ApiError> {
    logged(
        "open_stream",
        core.open_stream(Some(window.label().to_owned()), ChannelSink(channel))
            .await,
    )
}

/// Subscribe to a metric on a stream of the calling window.
///
/// # Errors
/// As [`Core::subscribe`].
#[tauri::command]
#[specta::specta]
pub async fn stream_subscribe<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    stream: StreamId,
    metric: MetricId,
    opts: SubscribeOpts,
) -> Result<SubId, ApiError> {
    logged(
        "stream_subscribe",
        core.subscribe(Some(window.label()), stream, metric, opts)
            .await,
    )
}

/// End a subscription of a stream of the calling window.
///
/// # Errors
/// As [`Core::unsubscribe`].
#[tauri::command]
#[specta::specta]
pub async fn stream_unsubscribe<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    stream: StreamId,
    sub: SubId,
) -> Result<(), ApiError> {
    logged(
        "stream_unsubscribe",
        core.unsubscribe(Some(window.label()), stream, sub).await,
    )
}

/// The window applied every frame up to `seq`.
///
/// # Errors
/// As [`Core::stream_ack`].
#[tauri::command]
#[specta::specta]
pub async fn stream_ack<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    stream: StreamId,
    seq: u32,
) -> Result<(), ApiError> {
    logged(
        "stream_ack",
        core.stream_ack(Some(window.label()), stream, seq).await,
    )
}

/// Latest sample of every subscription, the status and the links.
///
/// # Errors
/// As [`Core::stream_snapshot`].
#[tauri::command]
#[specta::specta]
pub async fn stream_snapshot<R: tauri::Runtime>(
    core: State<'_, Core>,
    window: tauri::Window<R>,
    stream: StreamId,
) -> Result<StreamSnapshot, ApiError> {
    logged(
        "stream_snapshot",
        core.stream_snapshot(Some(window.label()), stream).await,
    )
}

/// Stored rides, newest first.
///
/// # Errors
/// As [`Core::rides_list`].
#[tauri::command]
#[specta::specta]
pub async fn rides_list(core: State<'_, Core>) -> Result<Vec<RideRecord>, ApiError> {
    logged("rides_list", core.rides_list().await)
}

/// One stored ride with its summary.
///
/// # Errors
/// As [`Core::ride_summary`].
#[tauri::command]
#[specta::specta]
pub async fn ride_summary(core: State<'_, Core>, id: String) -> Result<RideRecord, ApiError> {
    logged("ride_summary", core.ride_summary(id).await)
}

/// The stored analysis of a ride; `pending` while it is queued.
///
/// # Errors
/// As [`Core::ride_analysis`].
#[tauri::command]
#[specta::specta]
pub async fn ride_analysis(
    core: State<'_, Core>,
    ride_id: String,
) -> Result<RideAnalysisView, ApiError> {
    logged("ride_analysis", core.ride_analysis(ride_id).await)
}

/// Analyse a closed ride again, before the backfill.
///
/// # Errors
/// As [`Core::analysis_rerun`].
#[tauri::command]
#[specta::specta]
pub async fn analysis_rerun(core: State<'_, Core>, ride_id: String) -> Result<(), ApiError> {
    logged("analysis_rerun", core.analysis_rerun(ride_id).await)
}
