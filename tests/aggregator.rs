//! Integration tests for the `review-aggregator` binary.
//!
//! These exercise the binary end-to-end (real subprocess via CARGO_BIN_EXE_*),
//! without requiring a live Claude Code CLI or network access.

mod common;

use common::*;
use std::fs;
use std::process::Command;

/// Run `review-aggregator` against a temp dev-notes tree and assert a plan is
/// produced with the expected sections.
#[test]
fn integration_review_aggregator_produces_plan() {
    let td = TempDir::new("aggregator");
    let project = "testproj";
    let timestamp = "20260101_000000";
    let reviews_dir = td.path.join(project).join("reviews").join(timestamp);
    fs::create_dir_all(&reviews_dir).unwrap();
    fs::write(reviews_dir.join("code-review.md"), FAKE_REVIEW).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .output()
        .expect("spawn review-aggregator");

    assert!(
        out.status.success(),
        "review-aggregator exited non-zero\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // json-output contract: stdout stays clean for piping/parsing; all human
    // log output (including the DONE summary anchor) goes to stderr.
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.trim().is_empty(),
        "review-aggregator must not write to stdout, got: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let done_line = stderr
        .lines()
        .find(|l| l.contains("DONE"))
        .expect("stderr must carry the DONE summary anchor");
    assert!(
        done_line.contains("findings=2") && done_line.contains("do_now="),
        "DONE line must carry finding/do_now counts, got: {done_line:?}"
    );
    assert!(
        done_line.contains("plan="),
        "DONE line must carry the plan path, got: {done_line:?}"
    );

    let plan_path = td
        .path
        .join(project)
        .join("plans")
        .join(format!("{}-plan.md", timestamp));
    assert!(
        plan_path.exists(),
        "plan file not created at {:?}",
        plan_path
    );

    let plan = fs::read_to_string(&plan_path).unwrap();
    assert!(plan.contains("Do Now"), "plan missing 'Do Now' section");
    assert!(
        plan.contains("SQL injection"),
        "plan missing aggregated finding"
    );
    assert!(plan.contains("CRITICAL"), "plan missing severity label");
    // The aggregator must strip parser-metadata lines (File:/Description:) from
    // the description body, so the generated plan must not duplicate them.
    // FAKE_REVIEW has 2 findings, both with a File:, so expect exactly 2 (one per
    // finding), not 4 (which would mean the body metadata leaked through).
    let file_count = plan.matches("**File:**").count();
    let desc_count = plan.matches("**Description:**").count();
    assert_eq!(file_count, 2, "File: metadata count wrong (leak/dup?)");
    assert_eq!(
        desc_count, 2,
        "Description: metadata count wrong (leak/dup?)"
    );
    assert!(
        !plan.contains("**Description:** This is a duplicate metadata line"),
        "duplicate metadata line leaked into plan body"
    );
    // clean_body must strip the "Description:" prefix but KEEP the text that
    // follows it — including the first line. Regression guard for the
    // prefix-strip bug where the whole first line was dropped.
    assert!(
        plan.contains("User input concatenated into a query string"),
        "first line of description was dropped by clean_body"
    );
    assert!(
        plan.contains("This second line must also survive aggregation"),
        "multi-line description body was not preserved"
    );
}

/// Regression (dogfood cycle 2, Fix 1): with `--dev-notes`, explicit
/// `--input-dir` and `--output` must win over auto-resolution. The pipeline
/// passes both paths; re-deriving the latest `reviews/<ts>/` and
/// `<ts>-plan.md` made it report a plan that was never written.
#[test]
fn integration_review_aggregator_explicit_paths_win_over_dev_notes() {
    let td = TempDir::new("aggregator-explicit");
    let project = "explicitproj";
    let explicit_ts = "20260101_000000";
    let latest_ts = "20260102_000000";

    let explicit_dir = td.path.join(project).join("reviews").join(explicit_ts);
    let latest_dir = td.path.join(project).join("reviews").join(latest_ts);
    fs::create_dir_all(&explicit_dir).unwrap();
    fs::create_dir_all(&latest_dir).unwrap();
    fs::write(
        explicit_dir.join("code-review.md"),
        "### [CRITICAL] explicit input finding\nFile: `src/old.rs`\nDescription: from the explicit input dir\n",
    )
    .unwrap();
    fs::write(
        latest_dir.join("code-review.md"),
        "### [CRITICAL] auto input finding\nFile: `src/new.rs`\nDescription: from the lexicographically latest dir\n",
    )
    .unwrap();

    let explicit_output = td.path.join("custom").join("explicit-plan.md");
    fs::create_dir_all(explicit_output.parent().unwrap()).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
            "--input-dir",
            explicit_dir.to_str().unwrap(),
            "--output",
            explicit_output.to_str().unwrap(),
        ])
        .output()
        .expect("spawn review-aggregator");
    assert!(
        out.status.success(),
        "review-aggregator exited non-zero\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("explicit --input-dir/--output win"),
        "aggregator should log that explicit paths won, got:\n{stderr}"
    );

    let plan = fs::read_to_string(&explicit_output).expect("explicit output plan not written");
    assert!(
        plan.contains("explicit input finding"),
        "explicit input dir was ignored:\n{plan}"
    );
    assert!(
        !plan.contains("auto input finding"),
        "aggregator read the latest dir instead of the explicit input dir:\n{plan}"
    );
    assert!(
        explicit_output.with_extension("json").is_file(),
        "sidecar must be written next to the explicit output"
    );

    // Auto-resolved plan for the latest timestamp must not exist: nothing
    // should be written to the dev-notes plans dir in explicit mode.
    let auto_plan = td
        .path
        .join(project)
        .join("plans")
        .join(format!("{}-plan.md", latest_ts));
    assert!(
        !auto_plan.exists(),
        "auto-resolved plan was written despite explicit paths: {}",
        auto_plan.display()
    );
}

/// JSON sidecar (architecture plan Task 2): alongside `<ts>-plan.md` the
/// aggregator must write `<ts>-plan.json`, a machine-readable mirror whose
/// items match what the markdown parser extracts from the md plan.
#[test]
fn integration_review_aggregator_writes_json_sidecar_matching_markdown() {
    let td = TempDir::new("aggregator-sidecar");
    let project = "sidecarproj";
    let timestamp = "20260101_000000";
    let reviews_dir = td.path.join(project).join("reviews").join(timestamp);
    fs::create_dir_all(&reviews_dir).unwrap();
    fs::write(reviews_dir.join("code-review.md"), FAKE_REVIEW).unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .status()
        .expect("spawn review-aggregator");
    assert!(status.success(), "review-aggregator exited non-zero");

    let plans_dir = td.path.join(project).join("plans");
    let sidecar_path = plans_dir.join(format!("{}-plan.json", timestamp));
    assert!(
        sidecar_path.exists(),
        "JSON sidecar not created at {:?}",
        sidecar_path
    );

    let sidecar_text = fs::read_to_string(&sidecar_path).unwrap();
    let plan_doc: serde_json::Value =
        serde_json::from_str(&sidecar_text).expect("sidecar is not valid JSON");

    // Structure: generated + items array.
    assert!(plan_doc["generated"].is_string(), "missing generated ts");
    let items = plan_doc["items"].as_array().expect("items is not an array");
    assert!(
        !items.is_empty(),
        "sidecar has no items despite FAKE_REVIEW"
    );

    // Item shape and content agreement with the markdown.
    for item in items {
        assert!(
            !item["title"].as_str().unwrap_or("").is_empty(),
            "empty title"
        );
        assert!(item["severity"].is_string(), "severity missing");
    }
    let titles: Vec<&str> = items.iter().filter_map(|i| i["title"].as_str()).collect();
    assert!(
        titles.iter().any(|t| t.contains("SQL injection")),
        "sidecar missing the aggregated finding; got {:?}",
        titles
    );

    // Every item title in the JSON appears in the markdown plan too.
    let md = fs::read_to_string(plans_dir.join(format!("{}-plan.md", timestamp))).unwrap();
    for t in &titles {
        assert!(md.contains(t), "sidecar title {t:?} absent from markdown");
    }
}

/// Run `review-aggregator` when there are no reviews: it should still succeed
/// and create an empty/placeholder plan rather than panic.
#[test]
fn integration_review_aggregator_no_reviews_is_ok() {
    let td = TempDir::new("aggregator-empty");
    let project = "empty";
    fs::create_dir_all(td.path.join(project).join("reviews")).unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .status()
        .expect("spawn review-aggregator");

    assert!(
        status.success(),
        "review-aggregator should handle empty input"
    );
}

/// Regression (plan finding: empty-plan fallback promised "generating empty
/// plan" then bailed when reviews/ itself didn't exist). A fresh project with
/// NO reviews directory at all must still get an empty plan, not an error.
#[test]
fn integration_review_aggregator_missing_reviews_dir_gets_empty_plan() {
    let td = TempDir::new("aggregator-no-dir");
    let project = "fresh";
    // Deliberately do NOT create <project>/reviews/.

    let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .status()
        .expect("spawn review-aggregator");

    assert!(
        status.success(),
        "missing reviews/ dir must produce an empty plan, not an error"
    );

    let plan = td.path.join(project).join("plans").join("empty-plan.md");
    assert!(
        plan.exists(),
        "empty plan not written at {}",
        plan.display()
    );
}

/// A review whose only finding classifies as "defer" (MINOR severity).
const DEFER_REVIEW: &str = r#"# Code Review Report

### [MINOR] Consider splitting the parser module
File: `src/parse.rs`
Description: The parse module mixes tokenizing and AST construction.
"#;

/// Carry-over end-to-end: run 1 produces plan P1 with a defer item. Carrying
/// the same finding forward must keep exactly ONE entry per identity while its
/// attempt counter rises (1 → 2 → 3, then WONTFIX). Regression: the aggregator
/// used to append the entire previous Defer section next to the fresh defer
/// slice, so one unchanged finding became 1 → 2 → 3 → 4 copies.
#[test]
fn integration_review_aggregator_carries_over_deferred_items() {
    let td = TempDir::new("aggregator-carryover");
    let project = "carryproj";
    let plans_dir = td.path.join(project).join("plans");

    // --- Run 1: produce P1 with one deferred finding ---
    let ts1 = "20260101_000000";
    let reviews1 = td.path.join(project).join("reviews").join(ts1);
    fs::create_dir_all(&reviews1).unwrap();
    fs::write(reviews1.join("code-review.md"), DEFER_REVIEW).unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
        ])
        .status()
        .expect("spawn review-aggregator (run 1)");
    assert!(status.success(), "run 1 exited non-zero");

    let p1_path = plans_dir.join(format!("{}-plan.md", ts1));
    let p1 = fs::read_to_string(&p1_path).unwrap();
    assert!(
        p1.contains("## 🟡 Defer to Next Phase"),
        "P1 missing defer section"
    );
    assert!(
        p1.contains("Consider splitting the parser module"),
        "P1 missing deferred finding"
    );

    // --- Runs 2..4: carry the previous plan forward, feeding the SAME
    // finding each time. Each plan must contain exactly one entry; attempts
    // rise 1, 2, 3 and the third carry flags the WONTFIX candidate. ---
    let mut previous_path = p1_path.clone();
    for (cycle, expected_attempt) in [(2u32, 1u32), (3, 2), (4, 3)] {
        let ts = format!("2026010{}_000000", cycle);
        let reviews = td.path.join(project).join("reviews").join(&ts);
        fs::create_dir_all(&reviews).unwrap();
        fs::write(reviews.join("code-review.md"), DEFER_REVIEW).unwrap();

        let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
            .args([
                "--dev-notes",
                "--dev-notes-root",
                td.path.to_str().unwrap(),
                "--project",
                project,
                "--carry-over-from",
            ])
            .arg(&previous_path)
            .status()
            .expect("spawn review-aggregator (carry cycle)");
        assert!(status.success(), "run {} exited non-zero", cycle);

        let path = plans_dir.join(format!("{}-plan.md", ts));
        let plan = fs::read_to_string(&path).unwrap();

        // The old assertion expected both `### Carried 1:` and
        // `### Deferred 1:` for the same finding; that duplication was the
        // bug. The corrected expectation is one entry, rendered as carried.
        assert_eq!(
            plan.matches("Consider splitting the parser module").count(),
            1,
            "run {} duplicated the carried finding",
            cycle
        );
        assert!(
            plan.contains("> Carried over from "),
            "run {} missing carried-over header",
            cycle
        );
        assert!(
            plan.contains("**Carried over:** from "),
            "run {} carried item missing provenance marker",
            cycle
        );
        assert!(
            plan.contains(&format!(", attempt {}", expected_attempt)),
            "run {} carried item not marked attempt {}",
            cycle,
            expected_attempt
        );
        assert!(
            plan.contains("### Carried 1: Consider splitting the parser module"),
            "run {} missing the single carried heading",
            cycle
        );
        assert!(
            !plan.contains("### Deferred 1:"),
            "run {} re-added the same finding as a fresh defer item",
            cycle
        );
        // Original title/severity/file info is preserved.
        assert!(plan.contains("**Severity:** MINOR"));
        assert!(plan.contains("`src/parse.rs`"));
        if expected_attempt >= 3 {
            assert!(
                plan.contains("WONTFIX candidate"),
                "run {} lost the WONTFIX marker",
                cycle
            );
        }

        // Markdown and JSON sidecar agree on the item count.
        let sidecar = fs::read_to_string(path.with_extension("json")).unwrap();
        let doc: auto_dev_pipeline::plan::Plan = serde_json::from_str(&sidecar).unwrap();
        let markdown_items = plan.matches("### Carried ").count()
            + plan.matches("### Deferred ").count()
            + plan.matches("### Fix ").count();
        assert_eq!(
            doc.items.len(),
            markdown_items,
            "run {} sidecar/markdown item counts diverged",
            cycle
        );

        previous_path = path;
    }

    // --- Missing carry-over file: warning, not failure ---
    let ts5 = "20260105_000000";
    let reviews5 = td.path.join(project).join("reviews").join(ts5);
    fs::create_dir_all(&reviews5).unwrap();
    fs::write(reviews5.join("code-review.md"), DEFER_REVIEW).unwrap();

    let status = Command::new(env!("CARGO_BIN_EXE_review-aggregator"))
        .args([
            "--dev-notes",
            "--dev-notes-root",
            td.path.to_str().unwrap(),
            "--project",
            project,
            "--carry-over-from",
            "/nonexistent/plan.md",
        ])
        .status()
        .expect("spawn review-aggregator (missing carry-over file)");
    assert!(
        status.success(),
        "missing --carry-over-from file must not fail"
    );
    let p5 = fs::read_to_string(plans_dir.join(format!("{}-plan.md", ts5))).unwrap();
    assert!(
        p5.contains("### Deferred 1: Consider splitting the parser module"),
        "missing carry-over file must still emit the fresh defer item"
    );
    assert!(
        !p5.contains("> Carried over from "),
        "missing carry-over file must not emit a carried header"
    );
}

const REVIEW_PARAPHRASE_A: &str = r#"### [CRITICAL] SQL injection in login query
File: `src/db.rs`
Description: User input is concatenated into the SQL query without parameters.

"#;

const REVIEW_PARAPHRASE_B: &str = r#"### [CRITICAL] Unsanitized input in SQL query
File: `src/db.rs`
Description: Login handler passes raw user input to the database query.

"#;

fn run_paraphrase_fixture(name: &str, extra_args: &[&str]) -> (String, String) {
    let td = TempDir::new(name);
    let project = "neardup";
    let timestamp = "20260104_000000";
    let reviews_dir = td.path.join(project).join("reviews").join(timestamp);
    fs::create_dir_all(&reviews_dir).unwrap();
    fs::write(reviews_dir.join("code-review.md"), REVIEW_PARAPHRASE_A).unwrap();
    fs::write(reviews_dir.join("security-review.md"), REVIEW_PARAPHRASE_B).unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_review-aggregator"));
    command.args([
        "--dev-notes",
        "--dev-notes-root",
        td.path.to_str().unwrap(),
        "--project",
        project,
    ]);
    command.args(extra_args);
    command.env_remove("TYPESAFE_API_KEY");
    command.env_remove("OPENROUTER_API_KEY");
    let out = command.output().expect("spawn review-aggregator");
    assert!(
        out.status.success(),
        "aggregator failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan_path = td
        .path
        .join(project)
        .join("plans")
        .join(format!("{timestamp}-plan.md"));
    let plan = fs::read_to_string(plan_path).expect("plan not written");
    (plan, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Near-duplicate dedup is strictly gated on --jev: without the flag the
/// output stays identical to the heuristic-only run.
#[test]
fn integration_near_duplicate_requires_jev_flag() {
    let (plan, stderr) = run_paraphrase_fixture("aggregator-near-dup-off", &[]);
    assert!(plan.contains("SQL injection in login query"));
    assert!(plan.contains("Unsanitized input in SQL query"));
    let done = stderr
        .lines()
        .find(|l| l.contains("DONE"))
        .expect("DONE anchor");
    assert!(
        done.contains("findings=2"),
        "no-flag run must keep both findings: {done}"
    );
}

/// With --jev but no API key, Jev degrades to the heuristic path and both
/// findings survive — the run never fails because of a missing key.
#[test]
fn integration_near_duplicate_without_key_keeps_both() {
    let (plan, stderr) = run_paraphrase_fixture("aggregator-near-dup-nokey", &["--jev"]);
    assert!(plan.contains("SQL injection in login query"));
    assert!(plan.contains("Unsanitized input in SQL query"));
    let done = stderr
        .lines()
        .find(|l| l.contains("DONE"))
        .expect("DONE anchor");
    assert!(
        done.contains("findings=2"),
        "missing-key run must keep both findings: {done}"
    );
}
