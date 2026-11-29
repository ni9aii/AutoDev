//! Integration tests for the `run-pipeline` binary (review / plan / full /
//! verify) and its observational metrics log.
//!
//! These exercise the binary end-to-end via real subprocesses, without
//! requiring a live Claude Code CLI or network access.

mod common;

use common::*;
use std::fs;
use std::process::Command;

/// Scratch git repository that satisfies the pipeline's prerequisite check.
fn git_repo(label: &str) -> TempDir {
    let td = TempDir::new(label);
    let init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&td.path)
        .status()
        .expect("git init");
    assert!(init.success(), "git init failed");
    td
}

/// Seed the hermes review dir for `ts` with one CRITICAL finding so
/// `plan`/`full` have a report to aggregate and a Do Now item to execute.
fn seed_review(td: &TempDir, project: &str, ts: &str) {
    let review_dir = td.path.join(project).join("reviews").join(ts);
    fs::create_dir_all(&review_dir).unwrap();
    fs::write(
        review_dir.join("code-review.md"),
        "### [CRITICAL] sample\nDescription\nFile: `src/lib.rs`\nLine: 1\n",
    )
    .unwrap();
}

/// Read and parse the per-project metrics log
/// (`<root>/<project>/metrics/metrics.jsonl`), one JSON object per line.
fn read_metrics(td: &TempDir, project: &str) -> Vec<serde_json::Value> {
    let path = td.path.join(project).join("metrics").join("metrics.jsonl");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("metrics log missing at {}: {e}", path.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("every metrics line is valid JSON"))
        .collect()
}

fn timing_keys(line: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = line["phase_timings_ms"]
        .as_object()
        .expect("phase_timings_ms is an object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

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
    // A failed run records nothing: metrics are only written on success.
    assert!(
        !td.path.join(project).join("metrics").exists(),
        "a failed run must not leave a metric behind"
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
    // The printed resume command must be exactly runnable: the real
    // `verify` phase, the pinned timestamp, the same project and dev-notes
    // root (the command `integration_run_pipeline_verify_phase_end_to_end`
    // below proves it parses and completes).
    assert!(
        combined.contains(&format!("AUTO_DEV_TIMESTAMP={ts} run-pipeline")),
        "resume command must pin the run timestamp, got:\n{}",
        combined
    );
    assert!(
        combined.contains(&format!(
            " verify --project {project} --dev-notes-root {}",
            td.path.display()
        )),
        "resume command must name verify + project + dev-notes root, got:\n{}",
        combined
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

/// Regression: `full` tells the operator to resume with `verify`, so
/// `verify` must be a real phase value that the binary accepts and runs.
/// End-to-end: arg parse → prerequisites → verify phase (local tests skipped:
/// no runner in the scratch repo; CI check warn-only: no origin, so no
/// network) → JSON summary.
#[test]
fn integration_run_pipeline_verify_phase_end_to_end() {
    let td = git_repo("run-verify");
    let project = "e2e-verify";

    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "verify",
            "--json",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .output()
        .expect("spawn run-pipeline");

    assert!(
        out.status.success(),
        "run-pipeline verify exited non-zero.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // `verify` completes on its own: no paused marker (that is `full` only).
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is not valid JSON");
    assert_eq!(value["status"], "success");
    assert_eq!(value["phase"], "verify");
    assert!(
        value.get("verification").is_none(),
        "verification marker must only appear for full, got: {value}"
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("=== PHASE 4: VERIFY ==="),
        "verify phase was not entered:\n{stderr}"
    );
    assert!(
        stderr.contains("Verification complete"),
        "verify phase did not complete:\n{stderr}"
    );
    assert!(
        !stderr.contains("Pipeline paused"),
        "verify must report completion, not the paused full state:\n{stderr}"
    );

    // The ci-check companion files its report under the root THIS run was
    // given (the root is forwarded, never re-resolved from the environment).
    let ci_dir = td.path.join(project).join("ci-reports");
    let has_report = fs::read_dir(&ci_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().ends_with("-ci-status.md"))
        })
        .unwrap_or(false);
    assert!(
        has_report,
        "ci-check report not written under {}",
        ci_dir.display()
    );

    // The run is timed under its own phase name.
    let metrics = read_metrics(&td, project);
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0]["phase"], "verify");
    assert_eq!(timing_keys(&metrics[0]), vec!["verify".to_string()]);
    assert!(metrics[0]["phase_timings_ms"]["verify"].is_u64());
}

/// `--help` is the first thing an operator reads: it must list the `verify`
/// resume phase and the three optional observational flags.
#[test]
fn integration_run_pipeline_help_documents_verify_and_metric_flags() {
    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .arg("--help")
        .output()
        .expect("spawn run-pipeline");
    assert!(out.status.success(), "--help must exit 0");
    let help = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for needle in ["verify", "--confirmed-fixes", "--regressions", "--cost-usd"] {
        assert!(
            help.contains(needle),
            "--help must mention {needle}:\n{help}"
        );
    }
}

/// A run with the cost-efficiency flags appends exactly one JSONL line under
/// `<root>/<project>/metrics/metrics.jsonl` carrying the supplied values, the
/// derived `net_fixes`, and the automatically measured phase timings. The
/// `--json` stdout summary is unchanged (metrics never go to stdout).
#[test]
fn integration_run_pipeline_metrics_record_supplied_values_and_timings() {
    let td = git_repo("run-metrics-flags");
    let project = "e2e-metrics";
    let ts = "20260101_000000";
    seed_review(&td, project, ts);

    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "full",
            "--json",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
            "--confirmed-fixes",
            "3",
            "--regressions",
            "1",
            "--cost-usd",
            "0.42",
        ])
        .env("AUTO_DEV_TIMESTAMP", ts)
        .output()
        .expect("spawn run-pipeline");

    assert!(
        out.status.success(),
        "run-pipeline full exited non-zero.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Backward-compatible summary shape: metric inputs are NOT echoed here.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("stdout is not valid JSON");
    assert_eq!(value["status"], "success");
    assert_eq!(value["verification"], "pending");
    assert!(
        value.get("confirmed_fixes").is_none() && value.get("net_fixes").is_none(),
        "metrics belong in the JSONL log, not the summary: {value}"
    );

    let metrics = read_metrics(&td, project);
    assert_eq!(metrics.len(), 1, "one run → one line");
    let m = &metrics[0];
    assert_eq!(m["timestamp"], ts);
    assert_eq!(m["project"], project);
    assert_eq!(m["phase"], "full");
    assert_eq!(m["confirmed_fixes"], 3);
    assert_eq!(m["regressions"], 1);
    assert_eq!(m["cost_usd"], 0.42);
    assert_eq!(m["net_fixes"], 2);
    // `full` executes review → aggregate → execute and stops before verify:
    // exactly those phases are timed.
    assert_eq!(timing_keys(m), vec!["aggregate", "execute", "review"]);
    let timings = m["phase_timings_ms"].as_object().expect("object");
    for (phase, ms) in timings {
        assert!(
            ms.is_u64(),
            "{phase} timing must be a non-negative integer, got {ms}"
        );
    }
    // `recorded_at` is an RFC 3339 instant.
    let recorded_at = m["recorded_at"].as_str().expect("recorded_at string");
    chrono::DateTime::parse_from_rfc3339(recorded_at).expect("recorded_at must be RFC 3339");
    // The derived rate is consistent with the measured time (or null only
    // when nothing was measured).
    let total_ms: f64 = timings.values().filter_map(|v| v.as_u64()).sum::<u64>() as f64;
    match m["net_fixes_per_minute"].as_f64() {
        Some(rate) => {
            let expected = 2.0 / (total_ms / 60_000.0);
            assert!(
                (rate - expected).abs() <= 1e-6 * expected.max(1.0),
                "rate {rate} inconsistent with {total_ms} ms (expected {expected})"
            );
        }
        None => assert_eq!(total_ms, 0.0, "rate may only be null for 0 ms"),
    }
}

/// Omitting the flags leaves every cost-efficiency field `null` — nothing is
/// invented — while the automatically measured timings are still recorded.
#[test]
fn integration_run_pipeline_metrics_without_flags_leave_nulls() {
    let td = git_repo("run-metrics-nulls");
    let project = "e2e-nulls";

    let out = Command::new(env!("CARGO_BIN_EXE_run-pipeline"))
        .args([
            td.path.to_str().unwrap(),
            "review",
            "--json",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .output()
        .expect("spawn run-pipeline");

    assert!(
        out.status.success(),
        "run-pipeline review exited non-zero.\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let metrics = read_metrics(&td, project);
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0]["phase"], "review");
    assert_eq!(timing_keys(&metrics[0]), vec!["review".to_string()]);
    for key in [
        "confirmed_fixes",
        "regressions",
        "cost_usd",
        "net_fixes",
        "net_fixes_per_minute",
    ] {
        assert!(
            metrics[0][key].is_null(),
            "{key} must be null when the flag is omitted, got {}",
            metrics[0][key]
        );
    }
}
