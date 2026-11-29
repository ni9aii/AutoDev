//! Integration tests for the `run-pipeline` binary (review / plan / full).
//!
//! These exercise the binary end-to-end via real subprocesses, without
//! requiring a live Claude Code CLI or network access.

mod common;

use common::*;
use std::fs;
use std::process::Command;

/// Run `run-pipeline` with `--json` and assert stdout is valid JSON with the
/// expected top-level fields (logs go to stderr, so stdout is JSON-only).
#[test]
fn integration_run_pipeline_json_is_valid() {
    let td = TempDir::new("run-json");
    // Point dev-notes at a temp dir so the run doesn't touch real notes.
    let status = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            ".",
            "review",
            "--json",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
        ])
        .output()
        .expect("spawn run-pipeline");

    assert!(status.status.success(), "run-pipeline exited non-zero");

    let stdout = String::from_utf8_lossy(&status.stdout);
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is not valid JSON");
    assert_eq!(value["status"], "success");
    assert_eq!(value["phase"], "review");
    assert_eq!(value["mode"], "hermes");
    assert!(value["version"].is_string());
    assert!(value["output_dir"].is_string());
}

/// End-to-end: `run-pipeline <git-repo> plan` must pass the git prerequisite
/// check and produce a plan file (empty when there are no reviews). Exercises
/// the full binary path: arg parse → prerequisites → aggregate phase.
#[test]
fn integration_run_pipeline_plan_end_to_end() {
    let td = TempDir::new("run-plan");
    let project = "e2e";
    // run-pipeline requires the target to be a git repository.
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&td.path)
        .status()
        .expect("git init");
    assert!(init.success(), "git init failed");

    fs::create_dir_all(td.path.join(project).join("reviews")).unwrap();
    // Aggregate phase requires at least one review report (guard). In hermes
    // mode the review phase targets <root>/<project>/reviews/<ts>/ — pinned
    // via AUTO_DEV_TIMESTAMP so the fixture lands in the right directory.
    let ts = "20260101_000000";
    let review_dir = td.path.join(project).join("reviews").join(ts);
    fs::create_dir_all(&review_dir).unwrap();
    fs::write(
        review_dir.join("code-review.md"),
        "### [MINOR] sample\nDescription\nFile: `src/lib.rs`\nLine: 1\n",
    )
    .unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "plan",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .env("AUTO_DEV_TIMESTAMP", "20260101_000000")
        .output()
        .expect("spawn run-pipeline");

    assert!(status.status.success(), "run-pipeline plan exited non-zero");

    // A plan file should have been written under <root>/<project>/plans/.
    let plans_dir = td.path.join(project).join("plans");
    assert!(plans_dir.exists(), "plans dir not created");
    let mut plans: Vec<_> = fs::read_dir(&plans_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        // Only markdown plans; the aggregator also writes a JSON sidecar
        // (<ts>-plan.json) which must not be picked up here.
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.ends_with("-plan.md"))
        })
        .collect();
    plans.sort_by_key(|e| e.file_name());
    assert!(!plans.is_empty(), "no plan file written");
    let plan = fs::read_to_string(plans[0].path()).unwrap();
    assert!(
        plan.contains("Auto-Dev Fix Plan"),
        "plan content unexpected"
    );
}

/// Guard (architecture plan Task 4): hermes-mode review phase only PRINTS
/// instructions — if the agent never ran them, the review dir contains no
/// reports. Aggregate must fail fast with an actionable message instead of
/// silently producing an empty plan.
#[test]
fn integration_run_pipeline_plan_fails_on_missing_reviews() {
    let td = TempDir::new("run-plan-guard");
    let project = "e2e-guard";

    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&td.path)
        .status()
        .expect("git init");
    assert!(init.success(), "git init failed");

    // Review dir exists but contains NO *-review.md files.
    fs::create_dir_all(td.path.join(project).join("reviews")).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "plan",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .env("AUTO_DEV_TIMESTAMP", "20260101_000000")
        .output()
        .expect("spawn run-pipeline");

    assert!(
        !out.status.success(),
        "aggregate must fail when no review reports exist"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        combined.contains("no review reports found"),
        "error should name the missing-reviews cause, got:\n{}",
        combined
    );
    // Resume-only contract: the failure must tell the operator to run the
    // reviewers and resume `plan` with the same pinned timestamp.
    assert!(
        combined.contains("resume this phase"),
        "error should be actionable about resuming, got:\n{}",
        combined
    );
    assert!(
        combined.contains("AUTO_DEV_TIMESTAMP=20260101_000000")
            && combined.contains("plan --project"),
        "error should include the exact resume command, got:\n{}",
        combined
    );
}

/// End-to-end: `run-pipeline <git-repo> full` must run review → aggregate →
/// execute instructions, then STOP BEFORE verify. Verifying the unmodified
/// tree would be a false readiness signal, so the test asserts the verify
/// phase is never called and the pending-verify message is emitted.
#[test]
fn integration_run_pipeline_full_stops_before_verify() {
    let td = TempDir::new("run-full");
    let project = "e2e-full";

    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&td.path)
        .status()
        .expect("git init");
    assert!(init.success(), "git init failed");

    fs::create_dir_all(td.path.join(project).join("reviews")).unwrap();
    // Aggregate phase requires at least one review report (guard); hermes
    // review dir is <root>/<project>/reviews/<ts>/ with the pinned timestamp.
    // A CRITICAL finding with a file becomes a Do Now item, so the execute
    // phase has instructions to print.
    let ts = "20260101_000000";
    let review_dir = td.path.join(project).join("reviews").join(ts);
    fs::create_dir_all(&review_dir).unwrap();
    fs::write(
        review_dir.join("code-review.md"),
        "### [CRITICAL] sample\nDescription\nFile: `src/lib.rs`\nLine: 1\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "full",
            "--json",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .env("AUTO_DEV_TIMESTAMP", "20260101_000000")
        .output()
        .expect("spawn run-pipeline");

    assert!(
        out.status.success(),
        "run-pipeline full exited non-zero.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // JSON summary stays backward compatible: status success, with the
    // additive optional `verification: "pending"` marker.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is not valid JSON");
    assert_eq!(value["status"], "success");
    assert_eq!(value["phase"], "full");
    assert_eq!(value["verification"], "pending");

    // Aggregate phase must have written exactly the plan path the pipeline
    // reports (this is the explicit-paths-win regression guard).
    let plan_path = td
        .path
        .join(project)
        .join("plans")
        .join(format!("{}-plan.md", ts));
    assert!(
        plan_path.is_file(),
        "expected plan not written at {}",
        plan_path.display()
    );

    let combined = format!("{}{}", stdout, String::from_utf8_lossy(&out.stderr));
    assert!(
        combined.contains("Execution instructions generated"),
        "execute phase did not print instructions"
    );
    assert!(
        combined.contains("Verification pending"),
        "pending-verify message was not emitted"
    );
    assert!(
        combined.contains("resume with") && combined.contains("verify"),
        "pending message should tell the operator to resume verify"
    );
    // Explicit negative: full must NOT run verify on the unmodified tree.
    assert!(
        !combined.contains("Verification complete"),
        "full must not call the verify phase"
    );
    assert!(
        !combined.contains("=== PHASE 4: VERIFY ==="),
        "full must not enter the verify phase"
    );
    assert!(
        !combined.contains("Pipeline complete"),
        "full must report paused-before-verify, not completion"
    );
}
