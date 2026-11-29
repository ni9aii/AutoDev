use anyhow::Context;
use auto_dev_pipeline::log;
use serde::Serialize;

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

    match pipeline.phase {
        Phase::Review => {
            pipeline.run_review_phase()?;
        }
        Phase::Plan => {
            let review_dir = pipeline.run_review_phase()?;
            pipeline.run_aggregate_phase(&review_dir)?;
        }
        Phase::Execute => {
            let plan_path = pipeline.resume_plan_path()?;
            pipeline.run_execute_phase(&plan_path)?;
        }
        Phase::Full => {
            let review_dir = pipeline.run_review_phase()?;
            let plan_path = pipeline.run_aggregate_phase(&review_dir)?;
            pipeline.run_execute_phase(&plan_path)?;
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
        Phase::Release => {
            let version = pipeline.version.as_ref().context(
                "Release phase requires --release-version argument (e.g., --release-version v0.5.0)",
            )?;
            pipeline.run_verify_phase()?;
            pipeline.run_release_phase(version)?;
        }
    }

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
