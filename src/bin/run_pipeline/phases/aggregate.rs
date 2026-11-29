use crate::Pipeline;
use anyhow::{Context, Result};
use auto_dev_pipeline::log;
use std::path::{Path, PathBuf};

impl Pipeline {
    pub(crate) fn run_aggregate_phase(&self, review_dir: &Path) -> Result<PathBuf> {
        log::log("=== PHASE 2: AGGREGATE ===");

        // Guard (Task 4): in hermes mode the review phase only prints
        // instructions; if the agent never ran them, the review dir holds no
        // reports. Fail fast with an actionable message instead of letting the
        // aggregator silently emit an empty plan. Reports may live directly in
        // the dir or in its per-run `<ts>` subdirectory — search recursively.
        let has_reports = walkdir::WalkDir::new(review_dir)
            .max_depth(2)
            .into_iter()
            .filter_map(|e| e.ok())
            .any(|e| {
                e.file_type().is_file()
                    && e.file_name()
                        .to_str()
                        .is_some_and(|n| n.ends_with("-review.md"))
            });
        if !has_reports {
            // Plan/Full are resume-oriented: the review phase only PRINTS
            // delegate_task instructions. Tell the operator exactly what to do
            // next and how to resume against the same timestamp.
            anyhow::bail!(
                "no review reports found in {} — the review phase only prints delegate_task \
                 instructions. Run the four reviewers first, then resume this phase with the \
                 pinned timestamp: AUTO_DEV_TIMESTAMP={} run-pipeline {} plan --project {} \
                 --dev-notes-root {}",
                review_dir.display(),
                self.timestamp,
                self.project_path.display(),
                self.project_name.as_deref().unwrap_or("unknown"),
                self.dev_notes_root.display()
            );
        }

        let plan_path = {
            // project_name is validated (allowlist) at Pipeline::new time, so
            // joining it onto the dev-notes root is safe.
            let project_name = self
                .project_name
                .clone()
                .unwrap_or_else(|| "unknown".to_string());
            let plans_dir =
                auto_dev_pipeline::devnotes::paths(&self.dev_notes_root, &project_name).plans;
            std::fs::create_dir_all(&plans_dir)?;
            plans_dir.join(format!("{}-plan.md", self.timestamp))
        };

        let req = auto_dev_pipeline::bin_contract::AggregateRequest {
            input_dir: review_dir.to_path_buf(),
            output: plan_path.clone(),
            project: self.project_name.clone(),
            dev_notes_root: Some(self.dev_notes_root.clone()),
        };
        let args = req.to_args();
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        let aggregator = auto_dev_pipeline::bin_contract::resolve_companion(
            auto_dev_pipeline::bin_contract::AGGREGATOR,
        );
        let output = self
            .runner
            .run(&aggregator, &arg_refs, None)
            .context("Failed to run review-aggregator")?;

        if !output.status.success() {
            // Fatal (plan finding: aggregate phase swallowed aggregator
            // failure and returned a plan path anyway): a failed aggregation
            // must stop Plan/Full here — otherwise execute later dies with a
            // generic "Failed to read plan file" (or worse, proceeds on a
            // stale plan) and the root cause is masked.
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "review-aggregator exited with code {:?}: {}",
                output.status.code(),
                stderr.trim()
            );
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        eprint!("{}", stdout);

        // The aggregator is a companion binary that may be an older build
        // (or a different mode) and used to re-derive --output from the
        // latest timestamp even when explicit paths were passed. Never report
        // a plan path we did not actually get: fail fast with both paths so
        // the mismatch is actionable instead of letting execute read a stale
        // or missing plan.
        if !plan_path.is_file() {
            anyhow::bail!(
                "review-aggregator reported success but did not write the expected plan \
                 artifact at {} (review input: {}). The aggregator ignored the requested \
                 --output path; explicit paths must win over --dev-notes auto-resolution. \
                 Check that review-aggregator is the companion built with this run-pipeline.",
                plan_path.display(),
                review_dir.display()
            );
        }
        let sidecar_path = plan_path.with_extension("json");
        if !sidecar_path.is_file() {
            log::warn(&format!(
                "Plan sidecar missing at {} — markdown plan is present, continuing",
                sidecar_path.display()
            ));
        }

        log::success(&format!(
            "Aggregation complete. Plan: {}",
            plan_path.display()
        ));
        Ok(plan_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use auto_dev_pipeline::process::{mock_output, MockRunner};
    use std::fs;

    fn fixture(label: &str, mock: MockRunner) -> (Pipeline, PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "autodev-aggregate-test-{}-{}-{}",
            label,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let root = base.join("notes");
        let project = "proj";
        let timestamp = "20260101_000000";
        let review_dir = root.join(project).join("reviews").join(timestamp);
        fs::create_dir_all(&review_dir).unwrap();
        fs::write(
            review_dir.join("code-review.md"),
            "### [MINOR] sample\nFile: `src/lib.rs`\nDescription: sample finding\n",
        )
        .unwrap();
        let plan_path = root
            .join(project)
            .join("plans")
            .join(format!("{}-plan.md", timestamp));

        let mut pipeline = Pipeline::test_default(Box::new(mock));
        pipeline.project_name = Some(project.to_string());
        pipeline.dev_notes_root = root;
        pipeline.timestamp = timestamp.to_string();

        (pipeline, review_dir, plan_path, base)
    }

    #[test]
    fn aggregate_succeeds_when_expected_plan_exists() {
        let mock = MockRunner::new();
        mock.push_response(mock_output(true, "", ""));
        let (pipeline, review_dir, plan_path, base) = fixture("ok", mock);

        // Simulate the aggregator writing exactly the requested path.
        fs::create_dir_all(plan_path.parent().unwrap()).unwrap();
        fs::write(&plan_path, "# plan\n").unwrap();

        let result = pipeline.run_aggregate_phase(&review_dir);
        assert!(result.is_ok(), "unexpected error: {:?}", result.err());
        assert_eq!(result.unwrap(), plan_path);
        assert!(plan_path.is_file());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn aggregate_fails_when_companion_writes_a_different_path() {
        let mock = MockRunner::new();
        // Success exit status but no artifact at the requested path: this is
        // the historical explicit-paths-lost regression.
        mock.push_response(mock_output(true, "DONE plan=/somewhere/else.md\n", ""));
        let (pipeline, review_dir, plan_path, base) = fixture("mismatch", mock);

        let err = pipeline
            .run_aggregate_phase(&review_dir)
            .expect_err("missing plan artifact must fail fast");
        let msg = err.to_string();
        assert!(
            msg.contains("did not write the expected plan artifact"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains(&plan_path.display().to_string()),
            "error must name the expected path: {msg}"
        );
        assert!(
            msg.contains(&review_dir.display().to_string()),
            "error must name the review input path: {msg}"
        );
        let _ = fs::remove_dir_all(base);
    }
}
