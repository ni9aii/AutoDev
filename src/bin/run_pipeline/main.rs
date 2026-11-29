use anyhow::Result;
use clap::{Parser, ValueEnum};
use std::path::PathBuf;

mod phases;
mod pipeline;

use crate::pipeline::build::Pipeline;

/// Available pipeline phases
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Phase {
    /// Run review → aggregate → execute, then stop before verify (resume
    /// with `verify` after applying the fixes)
    Full,
    /// Run review phase only
    Review,
    /// Run review + aggregate phases (requires pre-existing review reports)
    Plan,
    /// Run execute phase only against an existing review timestamp directory
    /// (resume/re-run execution after an interrupted run; pin the run with
    /// AUTO_DEV_TIMESTAMP so the plan file `<ts>-plan.md` is found)
    Execute,
    /// Run verify phase only (local tests + CI check) against the fixes you
    /// just applied; pin the run with AUTO_DEV_TIMESTAMP. This is the resume
    /// command `full` prints before it stops
    Verify,
    /// Run release phase (create git tag)
    Release,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Phase::Full => write!(f, "full"),
            Phase::Review => write!(f, "review"),
            Phase::Plan => write!(f, "plan"),
            Phase::Execute => write!(f, "execute"),
            Phase::Verify => write!(f, "verify"),
            Phase::Release => write!(f, "release"),
        }
    }
}

/// Auto-Dev Pipeline Entry Point
/// Orchestrates: review → aggregate → execute → verify
#[derive(Parser, Debug)]
#[command(name = "run-pipeline", version = env!("CARGO_PKG_VERSION"), about = "Auto-Dev Pipeline", disable_version_flag = true)]
struct Args {
    /// Project path
    #[arg(default_value = ".")]
    project_path: PathBuf,

    /// Phase to run
    #[arg(value_enum, default_value = "full")]
    phase: Phase,

    /// Version tag for release (e.g., v0.2.0)
    #[arg(short = 'V', long = "release-version")]
    version: Option<String>,

    /// Project name for dev-notes path construction
    #[arg(long)]
    project: Option<String>,

    /// Root directory for dev-notes (overrides $DEV_NOTES_ROOT and ~/Notes/dev-notes default)
    #[arg(long)]
    dev_notes_root: Option<PathBuf>,

    /// Emit a machine-readable JSON summary instead of the human log tail
    #[arg(long, default_value = "false")]
    json: bool,

    /// Fixes confirmed after verification (observational metric only)
    #[arg(long)]
    confirmed_fixes: Option<i64>,

    /// Regressions observed after verification (observational metric only)
    #[arg(long)]
    regressions: Option<i64>,

    /// Approximate cost of this cycle in USD (observational metric only)
    #[arg(long)]
    cost_usd: Option<f64>,
}

fn main() -> Result<()> {
    auto_dev_pipeline::log::auto_detect_no_color();
    let args = Args::parse();
    let pipeline = Pipeline::new(args)?;
    crate::pipeline::dispatch::run(&pipeline)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_phase_display() {
        assert_eq!(Phase::Full.to_string(), "full");
        assert_eq!(Phase::Review.to_string(), "review");
        assert_eq!(Phase::Plan.to_string(), "plan");
        assert_eq!(Phase::Execute.to_string(), "execute");
        assert_eq!(Phase::Verify.to_string(), "verify");
        assert_eq!(Phase::Release.to_string(), "release");
    }

    /// The resume command `full` prints (`run-pipeline <path> verify
    /// --project … --dev-notes-root …`) must parse: `verify` is a real
    /// phase value, and the metrics flags are all optional.
    #[test]
    fn test_args_parse_verify_resume_command_with_metric_flags() {
        let args = Args::parse_from([
            "run-pipeline",
            "/tmp/project",
            "verify",
            "--project",
            "my-project",
            "--dev-notes-root",
            "/tmp/notes",
            "--confirmed-fixes",
            "3",
            "--regressions",
            "1",
            "--cost-usd",
            "0.42",
        ]);
        assert_eq!(args.phase, Phase::Verify);
        assert_eq!(args.project.as_deref(), Some("my-project"));
        assert_eq!(args.confirmed_fixes, Some(3));
        assert_eq!(args.regressions, Some(1));
        assert_eq!(args.cost_usd, Some(0.42));
    }

    /// Without the metric flags every cost-efficiency input stays `None`, so
    /// the recorded metric carries `null`s instead of invented numbers.
    #[test]
    fn test_args_metric_flags_default_to_none() {
        let args = Args::parse_from(["run-pipeline", ".", "full"]);
        assert_eq!(args.phase, Phase::Full);
        assert_eq!(args.confirmed_fixes, None);
        assert_eq!(args.regressions, None);
        assert_eq!(args.cost_usd, None);
    }

    #[test]
    fn test_validate_version_accepts_valid() {
        assert!(auto_dev_pipeline::validation::validate_version("v1.0.0").is_ok());
        assert!(auto_dev_pipeline::validation::validate_version("1.0.0").is_ok());
        assert!(auto_dev_pipeline::validation::validate_version("v2.0.0-alpha").is_ok());
    }

    #[test]
    fn test_validate_version_rejects_invalid() {
        assert!(auto_dev_pipeline::validation::validate_version("").is_err());
        assert!(auto_dev_pipeline::validation::validate_version("not-a-version").is_err());
        assert!(auto_dev_pipeline::validation::validate_version("1.0").is_err());
        assert!(auto_dev_pipeline::validation::validate_version("-v1.0.0").is_err());
    }
}
