//! The analysis executor through the facade (ADR-0009 §2.2.6, §2.8 "Core"): a ride's end and a
//! forced end queue its analysis, `ride_analysis` and `analysis_rerun` refuse what §2.2.6 says,
//! IF/TSS read the ride's snapshot, and a model change re-analyses nothing.
use super::tests::{fake, riding, stall_engine};
use super::*;
use crate::dto::AnalysisStatus;
use crank_domain::analysis::ANALYSIS_VERSION;

async fn ended(core: &Core) -> String {
    let id = core.ride_end().await.unwrap().expect("a ride ended");
    core.0.analysis.analysed(&id, 1).await;
    id
}

#[tokio::test(start_paused = true)]
async fn a_ride_end_is_analysed_and_rerun_analyses_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let core = riding(&fake(vec![], false), dir.path()).await;
    let open_id = core
        .0
        .state
        .lock()
        .await
        .session
        .as_ref()
        .expect("a loaded ride")
        .ride_id
        .clone();
    assert_eq!(
        core.ride_analysis(open_id.clone()).await.unwrap().status,
        AnalysisStatus::Pending,
        "an open ride is not analysed yet"
    );
    assert_eq!(
        core.analysis_rerun(open_id).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    tokio::time::sleep(Duration::from_secs(100)).await;
    let id = ended(&core).await;
    assert_eq!(core.0.analysis.runs(&id), 1);
    let view = core.ride_analysis(id.clone()).await.unwrap();
    assert_eq!(view.status, AnalysisStatus::Ok, "{view:?}");
    let a = view.analysis.expect("the analysis");
    assert_eq!(view.version, Some(ANALYSIS_VERSION));
    assert!(a.duration_s >= 100, "{}", a.duration_s);
    assert!(!a.intervals.is_empty());

    core.analysis_rerun(id.clone()).await.unwrap();
    core.0.analysis.analysed(&id, 2).await;

    for code in [
        core.ride_analysis("nope".into()).await.unwrap_err().code,
        core.analysis_rerun("nope".into()).await.unwrap_err().code,
    ] {
        assert_eq!(code, ErrorCode::NotFound);
    }
}

/// §2.1.4, §2.2.2: IF and TSS use the FTP the ride was loaded with; a later change of the model
/// queues nothing, and a rerun still reads the snapshot.
#[tokio::test(start_paused = true)]
async fn if_uses_the_snapshot_and_a_model_change_reanalyses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let core = riding(&fake(vec![], false), dir.path()).await;
    tokio::time::sleep(Duration::from_secs(100)).await;
    let id = ended(&core).await;
    let snapshot_ftp = core
        .0
        .store
        .ride(&id)
        .unwrap()
        .unwrap()
        .athlete
        .expect("the snapshot")
        .snapshot()
        .ftp
        .expect("an FTP")
        .value;
    let if_of = |a: &crank_domain::analysis::RideAnalysis| {
        (
            *a.np_w.value().expect("NP over 100 s of riding"),
            *a.intensity_factor.value().expect("IF"),
        )
    };
    let a = core
        .ride_analysis(id.clone())
        .await
        .unwrap()
        .analysis
        .unwrap();
    let (np, i) = if_of(&a);
    assert!((i - np / snapshot_ftp).abs() < 1e-12);

    core.athlete_set("ftp".into(), snapshot_ftp + 50., None)
        .await
        .unwrap();
    core.0.analysis.settled().await;
    assert_eq!(
        core.0.analysis.runs(&id),
        1,
        "a model change queues nothing"
    );
    core.analysis_rerun(id.clone()).await.unwrap();
    core.0.analysis.analysed(&id, 2).await;
    let b = core.ride_analysis(id).await.unwrap().analysis.unwrap();
    assert_eq!(if_of(&b), (np, i), "the snapshot, not today's FTP");
}

/// §2.2.1 trigger 1: a ride the core ends by force is analysed (aborted rides are).
#[tokio::test(start_paused = true)]
async fn a_forced_end_queues_the_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let core = riding(&fake(vec![], false), dir.path()).await;
    stall_engine(&core);
    let end = core.ride_end_outcome().await.unwrap();
    let RideEnd::ForcedEnd(id) = end else {
        panic!("{end:?}")
    };
    core.0.analysis.analysed(&id, 1).await;
    assert_eq!(
        core.ride_analysis(id).await.unwrap().status,
        AnalysisStatus::Ok
    );
    core.0.stall.release();
}
