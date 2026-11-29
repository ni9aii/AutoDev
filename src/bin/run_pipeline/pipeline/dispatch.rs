use anyhow::Context;
use auto_dev_pipeline::log;
use auto_dev_pipeline::metrics::{self, CycleMetric};
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::Instant;

use crate::pipeline::build::Pipeline;
use crate::Phase;

/// Machine-readable result of a pipeline run (emitted with `--json`).
#[derive(Debug, Serialize)]
struct PipelineSummary<'a> {
    status: &'a str,
    version: &'a str,
    project: String,
    phase: String,
    mode: &'a str,
    timestamp: &'a str,
    output_dir: String,
    /// Additive, optional field: `"pending"` when `full` stopped after the
    /// execute instructions without verifying. Omitted for every other phase,
    /// so existing consumers keep the exact same JSON shape (and `status`
    /// remains backward compatible).
    #[serde(skip_serializing_if = "Option::is_none")]
    verification: Option<&'a str>,
}

/// Run one phase body and record its wall-clock duration (ms) under `name`.
///
/// The duration is measured with `Instant` around the phase call only, so
/// the header/prerequisite work and the final summary never inflate it.
/// `Pipeline` phases are agent-orchestrated (review/execute print
/// instructions for the operator's agent; the real work happens outside this
/// process), so these timings cover what `run-pipeline` itself executed.
fn timed<T>(
    timings: &mut BTreeMap<String, u128>,
    name: &str,
    body: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let start = Instant::now();
    let result = body();
    timings.insert(name.to_string(), start.elapsed().as_millis());
    result
}

/// Append one observational metric line for this run: the measured phase
/// timings plus the optional `--confirmed-fixes` / `--regressions` /
/// `--cost-usd` inputs and the fields derived from them.
///
/// Metrics never fail the run: a recording problem (unwritable dev-notes
/// root, rejected project name) is logged as a warning and the pipeline
/// result is unaffected. Nothing reads the log back to gate or decide
/// anything — there are no thresholds.
fn record_metrics(pipeline: &Pipeline, timings: &BTreeMap<String, u128>) {
    let project = pipeline.project_name.as_deref().unwrap_or("unknown");
    let mut metric = CycleMetric::new(
        &pipeline.timestamp,
        project,
        pipeline.phase.to_string(),
        timings.clone(),
        pipeline.confirmed_fixes,
        pipeline.regressions,
        pipeline.cost_usd,
    );
    // A paused `full` and a finished cycle are different observations even
    // when they share a pinned timestamp. Mark the paused row so an external
    // reader of metrics.jsonl can tell them apart.
    if matches!(pipeline.phase, crate::Phase::Full) {
        metric.verification = Some("pending".to_string());
    }
    match metrics::append_metric(&pipeline.dev_notes_root, project, &metric) {
        Ok(path) => log::log(&format!("Metrics recorded: {}", path.display())),
        Err(e) => log::warn(&format!(
            "Metrics not recorded (observational only — run result unaffected): {}",
            e
        )),
    }
}

/// Dispatch a built pipeline to its phase sequence.
pub(crate) fn run(pipeline: &Pipeline) -> anyhow::Result<()> {
    log::log(&format!(
        "Auto-Dev Pipeline v{} (Rust)",
        env!("CARGO_PKG_VERSION")
    ));
    log::log(&format!("Project: {}", pipeline.project_path.display()));
    log::log(&format!("Phase: {}", pipeline.phase));
    log::log("Mode: agent-orchestrated (delegate_task)");
    log::log(&format!("Output: {}", pipeline.output_dir.display()));

    pipeline.check_prerequisites()?;

    // Wall-clock duration of every phase that executes below, keyed by phase
    // name (`review`, `aggregate`, `execute`, `verify`, `release`).
    let mut timings: BTreeMap<String, u128> = BTreeMap::new();

    match pipeline.phase {
        Phase::Review => {
            timed(&mut timings, "review", || pipeline.run_review_phase())?;
        }
        Phase::Plan => {
            let review_dir = timed(&mut timings, "review", || pipeline.run_review_phase())?;
            timed(&mut timings, "aggregate", || {
                pipeline.run_aggregate_phase(&review_dir)
            })?;
        }
        Phase::Execute => {
            let plan_path = pipeline.resume_plan_path()?;
            timed(&mut timings, "execute", || {
                pipeline.run_execute_phase(&plan_path)
            })?;
        }
        Phase::Full => {
            let review_dir = timed(&mut timings, "review", || pipeline.run_review_phase())?;
            let plan_path = timed(&mut timings, "aggregate", || {
                pipeline.run_aggregate_phase(&review_dir)
            })?;
            timed(&mut timings, "execute", || {
                pipeline.run_execute_phase(&plan_path)
            })?;
            // Full is resume-oriented. Verifying here would run against the
            // UNMODIFIED tree and report a false readiness signal, so stop
            // after printing the execute instructions. The operator applies
            // the fixes, then resumes with the verify phase.
            log::warn(&format!(
                "Verification pending: full stops after execute instructions. Apply the fixes, \
                 then resume with: AUTO_DEV_TIMESTAMP={} run-pipeline {} verify --project {} \
                 --dev-notes-root {}",
                pipeline.timestamp,
                pipeline.project_path.display(),
                pipeline.project_name.as_deref().unwrap_or("unknown"),
                pipeline.dev_notes_root.display()
            ));
        }
        Phase::Verify => {
            timed(&mut timings, "verify", || pipeline.run_verify_phase())?;
        }
        Phase::Release => {
            let version = pipeline.version.as_ref().context(
                "Release phase requires --release-version argument (e.g., --release-version v0.5.0)",
            )?;
            timed(&mut timings, "verify", || pipeline.run_verify_phase())?;
            timed(&mut timings, "release", || {
                pipeline.run_release_phase(version)
            })?;
        }
    }

    // Reached only when every phase above succeeded: a failed run leaves no
    // (misleading) observation behind.
    record_metrics(pipeline, &timings);

    let verification = matches!(pipeline.phase, Phase::Full).then_some("pending");

    if pipeline.json {
        let summary = PipelineSummary {
            status: "success",
            version: env!("CARGO_PKG_VERSION"),
            project: pipeline.project_path.display().to_string(),
            phase: pipeline.phase.to_string(),
            mode: "hermes",
            timestamp: &pipeline.timestamp,
            output_dir: pipeline.output_dir.display().to_string(),
            verification,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).context("serialize JSON summary")?
        );
    } else if verification.is_some() {
        log::success("Pipeline paused before verify — apply the fixes, then resume with `verify`");
        log::log(&format!("Reports: {}", pipeline.output_dir.display()));
    } else {
        log::success("Pipeline complete!");
        log::log(&format!("Reports: {}", pipeline.output_dir.display()));
    }
    // DONE anchor goes to stderr in both modes: even a --json consumer keeps
    // a single greppable summary line, and stderr stays the human log.
    log::done(&format!(
        "status=success phase={} project={} output={}",
        pipeline.phase,
        pipeline.project_path.display(),
        pipeline.output_dir.display()
    ));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use auto_dev_pipeline::process::{mock_output, MockRunner, SystemRunner};
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    /// Unique scratch directory per test (same convention as the other
    /// pipeline modules).
    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "autodev-dispatch-test-{}-{}-{}",
            label,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    /// A scratch project that passes the git prerequisite check (`<dir>/.git`
    /// exists) and has no test runner, so `verify` skips local tests.
    fn git_project(label: &str) -> PathBuf {
        let dir = test_dir(label);
        std::fs::create_dir_all(dir.join(".git")).expect("mkdir .git");
        dir
    }

    fn read_metrics(root: &Path, project: &str) -> Vec<Value> {
        let path = root
            .join(project)
            .join("metrics")
            .join(metrics::METRICS_FILE);
        let text = std::fs::read_to_string(&path).expect("metrics file exists");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("every line is valid JSON"))
            .collect()
    }

    fn timing_keys(line: &Value) -> Vec<String> {
        line["phase_timings_ms"]
            .as_object()
            .expect("phase_timings_ms is an object")
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn dispatch_full_metric_marks_verification_pending() {
        let project_path = git_project("full-pending");
        let root = test_dir("full-pending-root");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Full;
        p.project_path = project_path;
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();
        p.timestamp = "20260101_000000".to_string();

        let timings = BTreeMap::from([("aggregate".to_string(), 12u128)]);
        record_metrics(&p, &timings);

        let lines = read_metrics(&root, "proj");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["phase"], "full");
        assert_eq!(lines[0]["verification"], "pending");
    }

    #[test]
    fn dispatch_records_review_phase_with_supplied_inputs() {
        let project_path = git_project("review");
        let root = test_dir("review-root");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Review;
        p.project_path = project_path.clone();
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();
        p.timestamp = "20260101_000000".to_string();
        p.confirmed_fixes = Some(3);
        p.regressions = Some(1);
        p.cost_usd = Some(0.5);

        run(&p).expect("dispatch run succeeds");

        let lines = read_metrics(&root, "proj");
        assert_eq!(lines.len(), 1);
        let m = &lines[0];
        assert_eq!(m["project"], "proj");
        assert_eq!(m["phase"], "review");
        assert_eq!(m["timestamp"], "20260101_000000");
        assert_eq!(m["confirmed_fixes"], 3);
        assert_eq!(m["regressions"], 1);
        assert_eq!(m["net_fixes"], 2);
        assert_eq!(m["cost_usd"], 0.5);
        assert!(
            m.get("verification").is_none(),
            "single-phase run is not paused"
        );
        assert_eq!(timing_keys(m), vec!["review".to_string()]);
        assert!(m["phase_timings_ms"]["review"].is_u64());
        // Derived rate is either consistent with the measured time or null
        // when the phase completed within the same millisecond.
        let total: u128 = m["phase_timings_ms"]["review"].as_u64().unwrap().into();
        match m["net_fixes_per_minute"].as_f64() {
            Some(rate) => {
                let expected = 2.0 / (total as f64 / 60_000.0);
                assert!((rate - expected).abs() < 1e-6, "{rate} vs {expected}");
            }
            None => assert_eq!(total, 0, "rate must only be null for 0 ms"),
        }

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_without_inputs_records_nulls_not_numbers() {
        let project_path = git_project("nulls");
        let root = test_dir("nulls-root");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Review;
        p.project_path = project_path.clone();
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();

        run(&p).expect("dispatch run succeeds");

        let lines = read_metrics(&root, "proj");
        assert_eq!(lines.len(), 1);
        for key in [
            "confirmed_fixes",
            "regressions",
            "cost_usd",
            "net_fixes",
            "net_fixes_per_minute",
        ] {
            assert!(
                lines[0][key].is_null(),
                "{key} must be null, got {}",
                lines[0][key]
            );
        }

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The resume command printed by `full` must be a real phase: `verify`
    /// runs the verify phase (mocked ci-check companion; no test runner in
    /// the scratch project) and is timed under its own name.
    #[test]
    fn dispatch_verify_phase_runs_and_is_timed() {
        let project_path = git_project("verify");
        let root = test_dir("verify-root");
        let mock = MockRunner::new();
        mock.push_response(mock_output(true, "", "ci-check: all good\n"));
        let mut p = Pipeline::test_default(Box::new(mock));
        p.phase = Phase::Verify;
        p.project_path = project_path.clone();
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();
        p.confirmed_fixes = Some(2);
        p.regressions = Some(0);

        run(&p).expect("verify dispatch succeeds");

        let lines = read_metrics(&root, "proj");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["phase"], "verify");
        assert_eq!(timing_keys(&lines[0]), vec!["verify".to_string()]);
        assert_eq!(lines[0]["net_fixes"], 2);

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_failed_phase_writes_no_metric() {
        // Plan needs review reports; the scratch review dir is empty, so the
        // aggregate phase fails and nothing may be recorded.
        let project_path = git_project("failed");
        let root = test_dir("failed-root");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Plan;
        p.project_path = project_path.clone();
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();
        p.confirmed_fixes = Some(1);

        assert!(run(&p).is_err(), "plan without reports must fail");
        assert!(
            !root.join("proj").join("metrics").exists(),
            "a failed run must not leave a metric behind"
        );

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_metrics_recording_failure_never_fails_the_run() {
        // The review phase can write its reviews dir, but a regular file sits
        // where the metrics directory must be created → create_dir_all fails.
        let project_path = git_project("unwritable");
        let root = test_dir("unwritable-root");
        let metrics_dir = root.join("proj").join("metrics");
        std::fs::create_dir_all(metrics_dir.parent().expect("parent")).expect("mkdir project");
        std::fs::write(&metrics_dir, b"").expect("write file in place of metrics dir");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Review;
        p.project_path = project_path.clone();
        p.project_name = Some("proj".to_string());
        p.dev_notes_root = root.clone();
        p.confirmed_fixes = Some(1);

        run(&p).expect("recording failure must not fail the run");
        // The run itself completed (reviews dir exists); only the metric is missing.
        assert!(root.join("proj").join("reviews").is_dir());
        assert!(!metrics_dir.is_dir());

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dispatch_invalid_project_name_skips_metrics_without_failing() {
        let project_path = git_project("badname");
        // `base` contains the root so the review phase's own (pre-existing,
        // unreachable-in-production) `../escape/reviews` fallback lands
        // inside the scratch area and is cleaned up with it.
        let base = test_dir("badname-base");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("mkdir root");
        let mut p = Pipeline::test_default(Box::new(SystemRunner));
        p.phase = Phase::Review;
        p.project_path = project_path.clone();
        // Pipeline::new validates the name before it ever reaches dispatch;
        // append_metric re-validates (defence in depth) and must reject it.
        p.project_name = Some("../escape".to_string());
        p.dev_notes_root = root.clone();

        run(&p).expect("invalid project name must not fail the run");
        assert!(
            !base.join("escape").join("metrics").exists(),
            "no metrics may be written for a rejected project name"
        );

        let _ = std::fs::remove_dir_all(&project_path);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn timed_records_elapsed_milliseconds_under_the_phase_name() {
        let mut timings = BTreeMap::new();
        let out = timed(&mut timings, "verify", || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            Ok(42)
        })
        .expect("body ok");
        assert_eq!(out, 42);
        assert_eq!(timings.keys().collect::<Vec<_>>(), vec!["verify"]);
        assert!(
            timings["verify"] >= 5,
            "at least the slept 5 ms: {}",
            timings["verify"]
        );
    }

    #[test]
    fn timed_propagates_the_body_error() {
        let mut timings = BTreeMap::new();
        let res: anyhow::Result<()> = timed(&mut timings, "release", || anyhow::bail!("boom"));
        assert!(res.is_err());
    }
}
