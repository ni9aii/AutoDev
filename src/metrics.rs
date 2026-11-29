//! Observational cost-efficiency metrics for pipeline cycles.
//!
//! Every successful `run-pipeline` run appends one JSON line to
//! `<dev_notes_root>/<project>/metrics/metrics.jsonl`. The log is
//! append-only and **purely observational**: nothing in AutoDev reads it back
//! to gate, warn, or decide anything, and there are no thresholds. It exists
//! so cost/efficiency observations accumulate across cycles and can be
//! aggregated afterwards (by hand or external tooling) to judge overall
//! effectiveness.
//!
//! Optional inputs that were not supplied stay `null` in the JSON — numbers
//! are never invented.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// File name of the per-project metrics log inside `metrics/`.
pub const METRICS_FILE: &str = "metrics.jsonl";

/// One cycle observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CycleMetric {
    /// Run timestamp (`YYYYMMDD_HHMMSS`) — the key shared with the run's
    /// reviews and plans.
    pub timestamp: String,
    /// When this record was written (RFC 3339, UTC).
    pub recorded_at: String,
    /// Project name (validated dev-notes directory component).
    pub project: String,
    /// Pipeline phase that ran: `full`, `review`, `plan`, `execute`,
    /// `verify` or `release`.
    pub phase: String,
    /// Wall-clock duration of every phase that actually executed, in
    /// milliseconds, keyed by phase name (`review`, `aggregate`, `execute`,
    /// `verify`, `release`). Sorted by key.
    pub phase_timings_ms: BTreeMap<String, u128>,
    /// Fixes confirmed after verification (`--confirmed-fixes`); `null` when
    /// not supplied.
    pub confirmed_fixes: Option<i64>,
    /// Regressions observed after verification (`--regressions`); `null`
    /// when not supplied.
    pub regressions: Option<i64>,
    /// Approximate cost of the cycle in USD (`--cost-usd`); `null` when not
    /// supplied.
    pub cost_usd: Option<f64>,
    /// `confirmed_fixes - regressions`; `null` when either input is missing.
    pub net_fixes: Option<i64>,
    /// `net_fixes` per minute of measured phase time; `null` when
    /// `net_fixes` is unknown or the measured time is 0 ms.
    pub net_fixes_per_minute: Option<f64>,
    /// `"pending"` when this row was written by a `full` run that stopped
    /// after execute instructions. Absent for single-phase runs and for the
    /// resumed `verify`, so a paused cycle is not mistaken for a finished one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
}

impl CycleMetric {
    /// Build the record for a finished run. `recorded_at` is the current time
    /// (RFC 3339 UTC); the derived fields are computed from the inputs and
    /// stay `None` whenever an input is missing.
    pub fn new(
        timestamp: impl Into<String>,
        project: impl Into<String>,
        phase: impl Into<String>,
        phase_timings_ms: BTreeMap<String, u128>,
        confirmed_fixes: Option<i64>,
        regressions: Option<i64>,
        cost_usd: Option<f64>,
    ) -> Self {
        let net = net_fixes(confirmed_fixes, regressions);
        let net_fixes_per_minute = net_fixes_per_minute(net, total_ms(&phase_timings_ms));
        Self {
            timestamp: timestamp.into(),
            recorded_at: now_rfc3339(),
            project: project.into(),
            phase: phase.into(),
            phase_timings_ms,
            confirmed_fixes,
            regressions,
            cost_usd,
            net_fixes: net,
            net_fixes_per_minute,
            verification: None,
        }
    }
}

/// `confirmed - regressions`, or `None` when either count is unknown.
pub fn net_fixes(confirmed: Option<i64>, regressions: Option<i64>) -> Option<i64> {
    Some(confirmed? - regressions?)
}

/// Total measured wall-clock time across all recorded phases, in ms.
pub fn total_ms(phase_timings_ms: &BTreeMap<String, u128>) -> u128 {
    phase_timings_ms.values().sum()
}

/// Net fixes per minute of measured phase time. `None` when the net is
/// unknown or nothing was measured (0 ms): dividing by zero is meaningless
/// and the value must never be invented.
pub fn net_fixes_per_minute(net: Option<i64>, total_ms: u128) -> Option<f64> {
    let net = net?;
    if total_ms == 0 {
        return None;
    }
    Some(net as f64 / (total_ms as f64 / 60_000.0))
}

/// Current time as RFC 3339 UTC with second precision,
/// e.g. `2026-11-30T02:26:00Z`.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Append one record as a JSON line to
/// `<root>/<project>/metrics/metrics.jsonl`, creating the directory when
/// needed. Returns the file path.
///
/// `project` is validated before it is joined onto `root` (same allowlist as
/// every other dev-notes path), so a traversal name is rejected instead of
/// escaping the dev-notes root.
pub fn append_metric(root: &Path, project: &str, metric: &CycleMetric) -> Result<PathBuf> {
    crate::validation::validate_project_name(project).map_err(|e| anyhow::anyhow!(e))?;
    let dir = crate::devnotes::paths(root, project).metrics;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create metrics directory {}", dir.display()))?;
    let path = dir.join(METRICS_FILE);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("Failed to open metrics file {}", path.display()))?;
    let mut line = serde_json::to_string(metric).context("Failed to serialize cycle metric")?;
    line.push('\n');
    file.write_all(line.as_bytes())
        .with_context(|| format!("Failed to append to {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn timings(entries: &[(&str, u128)]) -> BTreeMap<String, u128> {
        entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    /// Unique scratch directory per test (same convention as the other
    /// modules: no extra dev-dependency).
    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "autodev-metrics-test-{}-{}-{}",
            label,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn read_lines(path: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(path).expect("read metrics file");
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("every line is valid JSON"))
            .collect()
    }

    // --- computation -------------------------------------------------------

    #[test]
    fn net_fixes_needs_both_inputs() {
        assert_eq!(net_fixes(Some(5), Some(2)), Some(3));
        // A regression-heavy cycle is allowed to go negative — it is an
        // observation, not a clamped value.
        assert_eq!(net_fixes(Some(1), Some(4)), Some(-3));
        assert_eq!(net_fixes(Some(5), None), None);
        assert_eq!(net_fixes(None, Some(2)), None);
        assert_eq!(net_fixes(None, None), None);
    }

    #[test]
    fn net_fixes_per_minute_is_none_without_data_or_time() {
        assert_eq!(net_fixes_per_minute(None, 60_000), None);
        assert_eq!(net_fixes_per_minute(Some(3), 0), None);
    }

    #[test]
    fn net_fixes_per_minute_scales_with_measured_time() {
        // 3 net fixes in one measured minute → 3/min; in 30 s → 6/min.
        let one_minute = net_fixes_per_minute(Some(3), 60_000).expect("value");
        assert!((one_minute - 3.0).abs() < 1e-9, "{one_minute}");
        let half_minute = net_fixes_per_minute(Some(3), 30_000).expect("value");
        assert!((half_minute - 6.0).abs() < 1e-9, "{half_minute}");
    }

    #[test]
    fn total_ms_sums_every_phase() {
        assert_eq!(total_ms(&timings(&[("review", 5), ("aggregate", 7)])), 12);
        assert_eq!(total_ms(&BTreeMap::new()), 0);
    }

    #[test]
    fn new_derives_fields_and_stamps_rfc3339_recorded_at() {
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "full",
            timings(&[("review", 60_000), ("execute", 0)]),
            Some(4),
            Some(1),
            Some(1.25),
        );
        assert_eq!(m.timestamp, "20260101_000000");
        assert_eq!(m.project, "proj");
        assert_eq!(m.phase, "full");
        assert_eq!(m.confirmed_fixes, Some(4));
        assert_eq!(m.regressions, Some(1));
        assert_eq!(m.cost_usd, Some(1.25));
        assert_eq!(m.net_fixes, Some(3));
        let per_minute = m.net_fixes_per_minute.expect("measured time > 0");
        assert!((per_minute - 3.0).abs() < 1e-9, "{per_minute}");
        // `recorded_at` is a real RFC 3339 instant in UTC.
        let parsed = chrono::DateTime::parse_from_rfc3339(&m.recorded_at)
            .expect("recorded_at must be RFC 3339");
        assert_eq!(parsed.offset().local_minus_utc(), 0);
    }

    #[test]
    fn new_leaves_derived_fields_none_when_inputs_are_missing() {
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "review",
            timings(&[("review", 60_000)]),
            None,
            None,
            None,
        );
        assert_eq!(m.confirmed_fixes, None);
        assert_eq!(m.regressions, None);
        assert_eq!(m.cost_usd, None);
        assert_eq!(m.net_fixes, None);
        // Measured time exists but the net is unknown → still None.
        assert_eq!(m.net_fixes_per_minute, None);
    }

    #[test]
    fn new_drops_per_minute_when_nothing_was_measured() {
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "review",
            timings(&[]),
            Some(4),
            Some(1),
            None,
        );
        assert_eq!(m.net_fixes, Some(3));
        assert_eq!(m.net_fixes_per_minute, None);
    }

    #[test]
    fn now_rfc3339_is_utc_with_second_precision() {
        let s = now_rfc3339();
        assert!(s.ends_with('Z'), "{s}");
        chrono::DateTime::parse_from_rfc3339(&s).expect("RFC 3339");
    }

    // --- JSONL append / read ------------------------------------------------

    #[test]
    fn append_metric_creates_dirs_and_writes_one_json_line() {
        let root = test_dir("append");
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "full",
            timings(&[("review", 5), ("aggregate", 7), ("execute", 9)]),
            Some(3),
            Some(1),
            Some(0.42),
        );

        let path = append_metric(&root, "proj", &m).expect("append");
        assert_eq!(path, root.join("proj").join("metrics").join(METRICS_FILE));

        let lines = read_lines(&path);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0], serde_json::to_value(&m).expect("to value"));
        assert_eq!(lines[0]["project"], "proj");
        assert_eq!(lines[0]["phase"], "full");
        assert_eq!(lines[0]["timestamp"], "20260101_000000");
        assert_eq!(lines[0]["net_fixes"], 2);
        assert_eq!(lines[0]["cost_usd"], 0.42);
        // BTreeMap → sorted, stable key order in the JSON object.
        let keys: Vec<&str> = lines[0]["phase_timings_ms"]
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["aggregate", "execute", "review"]);

        // Round-trips through the typed model as well.
        let typed: CycleMetric = serde_json::from_value(lines[0].clone()).expect("roundtrip");
        assert_eq!(typed, m);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn append_metric_is_append_only_and_keeps_order() {
        let root = test_dir("append-only");
        let first = CycleMetric::new(
            "20260101_000000",
            "proj",
            "review",
            timings(&[]),
            None,
            None,
            None,
        );
        let second = CycleMetric::new(
            "20260102_000000",
            "proj",
            "verify",
            timings(&[("verify", 10)]),
            Some(2),
            Some(0),
            None,
        );

        let path = append_metric(&root, "proj", &first).expect("first");
        let again = append_metric(&root, "proj", &second).expect("second");
        assert_eq!(path, again, "same project → same file");

        let lines = read_lines(&path);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["timestamp"], "20260101_000000");
        assert_eq!(lines[1]["timestamp"], "20260102_000000");

        // Projects never share a log.
        let other = append_metric(&root, "other", &first).expect("other project");
        assert_eq!(other, root.join("other").join("metrics").join(METRICS_FILE));
        assert_eq!(read_lines(&other).len(), 1);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn append_metric_serializes_missing_inputs_as_null() {
        let root = test_dir("nulls");
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "plan",
            timings(&[]),
            None,
            None,
            None,
        );
        let path = append_metric(&root, "proj", &m).expect("append");
        let text = std::fs::read_to_string(&path).expect("read");
        // Every optional key is present and explicitly null — nothing is
        // invented and nothing is silently omitted.
        for key in [
            "confirmed_fixes",
            "regressions",
            "cost_usd",
            "net_fixes",
            "net_fixes_per_minute",
        ] {
            assert!(
                text.contains(&format!("\"{key}\":null")),
                "missing null {key} in: {text}"
            );
        }
        assert!(text.ends_with('\n'), "JSONL lines are newline-terminated");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn append_metric_rejects_invalid_project_name_before_touching_disk() {
        let root = test_dir("invalid-name");
        let m = CycleMetric::new(
            "20260101_000000",
            "..",
            "review",
            timings(&[]),
            None,
            None,
            None,
        );
        for bad in ["../escape", "foo/bar", "", ".git", "CON"] {
            let err = match append_metric(&root, bad, &m) {
                Err(e) => e,
                Ok(_) => panic!("'{bad}' must be rejected"),
            };
            assert!(err.to_string().contains("roject name"), "{bad}: {err}");
        }
        // Nothing was created at or above the root.
        assert!(
            !root.join("metrics").exists() && !root.join("escape").exists(),
            "no directory may be created for a rejected name"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn append_metric_reports_unwritable_root() {
        // A file in place of the dev-notes root: create_dir_all must fail
        // with a contextual error instead of panicking.
        let root = test_dir("unwritable");
        let file_as_root = root.join("not-a-dir");
        std::fs::write(&file_as_root, b"").expect("write file");
        let m = CycleMetric::new(
            "20260101_000000",
            "proj",
            "review",
            timings(&[]),
            None,
            None,
            None,
        );
        let err = append_metric(&file_as_root, "proj", &m).expect_err("file-as-root must fail");
        assert!(err.to_string().contains("metrics directory"), "{err}");
        let _ = std::fs::remove_dir_all(root);
    }
}
