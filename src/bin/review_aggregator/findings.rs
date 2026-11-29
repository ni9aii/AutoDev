//! Finding data model, classification, deduplication and prioritization.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Bounds on how many pairs are ever sent to Jev (one batched request).
const MAX_NEAR_PAIRS: usize = 24;
const MAX_PAIRS_PER_FINDING: usize = 3;
const MIN_TOKEN_LEN: usize = 4;
const MIN_SHARED_TOKENS: usize = 2;

/// Triage decision for a finding (Task 5: typed, was a free-form String).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Classification {
    #[serde(rename = "do_now")]
    DoNow,
    #[serde(rename = "defer")]
    Defer,
}

/// Who produced the final classification. `Heuristic` when --jev is off;
/// `Jev` when Jev's verdict was accepted; `HeuristicFallback` when Jev was
/// consulted but its answer was rejected (low confidence, transport error,
/// unknown answer type) and the heuristic verdict stood. Additive
/// provenance only — consumers keep reading `do_now`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ClassificationSource {
    #[serde(rename = "heuristic")]
    Heuristic,
    #[serde(rename = "jev")]
    Jev,
    #[serde(rename = "heuristic_fallback")]
    HeuristicFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Finding {
    pub(crate) role: String,
    pub(crate) severity: String,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) file: Option<String>,
    pub(crate) line: Option<usize>,
    pub(crate) classification: Classification,
    pub(crate) source: ClassificationSource,
}

pub(crate) fn classify_finding(
    severity: &str,
    file: &Option<String>,
    body: &str,
) -> Classification {
    use auto_dev_pipeline::severity::Severity;
    let is_critical = matches!(
        severity.parse::<Severity>(),
        Ok(Severity::Critical) | Ok(Severity::Important)
    );
    let has_file = file.is_some();
    let is_simple = !body.contains("refactor")
        && !body.contains("architecture")
        && !body.contains("cross-module")
        && !body.contains("redesign");

    if is_critical && has_file && is_simple {
        Classification::DoNow
    } else {
        Classification::Defer
    }
}

/// Normalized key used to detect the same finding reported by multiple reviewers.
fn dedup_key(finding: &Finding) -> String {
    format!(
        "{}|{}|{}",
        finding.severity.trim().to_lowercase(),
        finding.title.trim().to_lowercase(),
        finding.file.as_deref().unwrap_or("").trim().to_lowercase()
    )
}

/// Removes findings that share a severity+title+file key, keeping the first occurrence.
pub(crate) fn dedup_findings(findings: Vec<Finding>) -> Vec<Finding> {
    let mut seen = HashSet::new();
    findings
        .into_iter()
        .filter(|f| seen.insert(dedup_key(f)))
        .collect()
}

fn normalized_file(finding: &Finding) -> Option<String> {
    finding
        .file
        .as_ref()
        .map(|p| p.trim().trim_start_matches("./").to_lowercase())
}

fn title_tokens(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= MIN_TOKEN_LEN)
        .map(str::to_string)
        .collect()
}

/// Cheap deterministic prefilter for pairs worth asking Jev about: the same
/// normalized file, or at least two shared title tokens. Bounded so a single
/// review batch cannot turn into an unbounded number of model questions.
pub(crate) fn near_duplicate_candidates(findings: &[Finding]) -> Vec<(usize, usize)> {
    let files: Vec<Option<String>> = findings.iter().map(normalized_file).collect();
    let tokens: Vec<HashSet<String>> = findings.iter().map(|f| title_tokens(&f.title)).collect();
    let mut asked = vec![0usize; findings.len()];
    let mut pairs = Vec::new();

    for j in 0..findings.len() {
        for i in 0..j {
            if pairs.len() >= MAX_NEAR_PAIRS
                || asked[i] >= MAX_PAIRS_PER_FINDING
                || asked[j] >= MAX_PAIRS_PER_FINDING
            {
                return pairs;
            }
            let same_file = matches!((&files[i], &files[j]), (Some(a), Some(b)) if a == b);
            let shared_tokens = tokens[i].intersection(&tokens[j]).count();
            if !same_file && shared_tokens < MIN_SHARED_TOKENS {
                continue;
            }
            pairs.push((i, j));
            asked[i] += 1;
            asked[j] += 1;
        }
    }
    pairs
}

/// Remove near-duplicate findings using verdicts supplied by the caller
/// (indexed by original positions). Survivors are chosen first-wins: the
/// earliest finding keeps its role, severity, file, line and heuristic
/// verdict, exactly like exact deduplication.
pub(crate) fn dedup_near_findings_with(
    findings: Vec<Finding>,
    is_duplicate: impl Fn(usize, usize) -> bool,
) -> Vec<Finding> {
    let duplicates: HashSet<(usize, usize)> = near_duplicate_candidates(&findings)
        .into_iter()
        .filter(|&(i, j)| is_duplicate(i, j))
        .collect();

    let mut kept_indices: Vec<usize> = Vec::with_capacity(findings.len());
    let mut kept: Vec<Finding> = Vec::with_capacity(findings.len());
    for (j, finding) in findings.into_iter().enumerate() {
        if kept_indices.iter().any(|&i| duplicates.contains(&(i, j))) {
            continue;
        }
        kept_indices.push(j);
        kept.push(finding);
    }
    kept
}

pub(crate) fn prioritize_findings(findings: &[Finding]) -> Vec<Finding> {
    use auto_dev_pipeline::severity::Severity;
    // Rank by typed severity (Critical=0, Important=1, Minor=2); unknown sorts last.
    let severity_rank = |s: &str| s.parse::<Severity>().map(|sv| sv as u8).unwrap_or(u8::MAX);

    let mut sorted = findings.to_vec();
    sorted.sort_by_key(|f| (severity_rank(&f.severity), f.role.clone(), f.title.clone()));
    sorted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(role: &str, severity: &str, title: &str, file: Option<&str>) -> Finding {
        Finding {
            role: role.to_string(),
            severity: severity.to_string(),
            title: title.to_string(),
            description: String::new(),
            file: file.map(|f| f.to_string()),
            line: None,
            classification: Classification::DoNow,
            source: ClassificationSource::Heuristic,
        }
    }

    #[test]
    fn test_dedup_removes_same_finding_from_different_reviewers() {
        let findings = vec![
            finding("code", "CRITICAL", "SQL injection", Some("src/db.rs")),
            finding("security", "CRITICAL", "SQL injection", Some("src/db.rs")),
        ];
        let deduped = dedup_findings(findings);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].role, "code");
    }

    #[test]
    fn test_dedup_keeps_distinct_findings() {
        let findings = vec![
            finding("code", "CRITICAL", "SQL injection", Some("src/db.rs")),
            finding(
                "security",
                "IMPORTANT",
                "Missing auth check",
                Some("src/auth.rs"),
            ),
        ];
        let deduped = dedup_findings(findings);
        assert_eq!(deduped.len(), 2);
    }

    #[test]
    fn test_dedup_key_case_and_whitespace_insensitive() {
        let findings = vec![
            finding("code", "CRITICAL", "  SQL Injection ", Some("src/db.rs")),
            finding("security", "critical", "sql injection", Some("SRC/DB.RS")),
        ];
        let deduped = dedup_findings(findings);
        assert_eq!(deduped.len(), 1);
    }

    #[test]
    fn test_near_duplicate_candidates_prefilters_by_file_or_title() {
        let findings = vec![
            finding(
                "code",
                "CRITICAL",
                "SQL injection in login query",
                Some("src/db.rs"),
            ),
            finding(
                "security",
                "IMPORTANT",
                "Unsanitized input reaches SQL query",
                Some("src/db.rs"),
            ),
            finding(
                "devops",
                "MINOR",
                "Missing HTTP header",
                Some("src/http.rs"),
            ),
        ];
        assert_eq!(near_duplicate_candidates(&findings), vec![(0, 1)]);
    }

    #[test]
    fn test_near_dedup_keeps_first_occurrence_when_duplicate() {
        let findings = vec![
            finding("code", "CRITICAL", "SQL injection query", Some("src/db.rs")),
            finding(
                "security",
                "IMPORTANT",
                "Unsanitized input in SQL query",
                Some("src/db.rs"),
            ),
            finding(
                "devops",
                "MINOR",
                "Missing HTTP header",
                Some("src/http.rs"),
            ),
        ];
        let kept = dedup_near_findings_with(findings, |_, _| true);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].role, "code");
        assert_eq!(kept[0].severity, "CRITICAL");
        assert_eq!(kept[1].role, "devops");
    }

    #[test]
    fn test_near_dedup_keeps_both_when_distinct() {
        let findings = vec![
            finding("code", "CRITICAL", "SQL injection query", Some("src/db.rs")),
            finding(
                "security",
                "IMPORTANT",
                "Unsanitized input in SQL query",
                Some("src/db.rs"),
            ),
        ];
        let kept = dedup_near_findings_with(findings, |_, _| false);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn test_near_dedup_chain_keeps_only_first() {
        let findings = vec![
            finding("code", "CRITICAL", "SQL injection query", Some("src/db.rs")),
            finding(
                "security",
                "IMPORTANT",
                "Unsanitized input in SQL query",
                Some("src/db.rs"),
            ),
            finding(
                "devops",
                "MINOR",
                "Query does not escape input",
                Some("src/db.rs"),
            ),
        ];
        let kept = dedup_near_findings_with(findings, |_, _| true);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].role, "code");
    }

    #[test]
    fn test_prioritize_orders_by_typed_severity() {
        let findings = vec![
            finding("code", "MINOR", "m", None),
            finding("code", "CRITICAL", "c", None),
            finding("code", "IMPORTANT", "i", None),
        ];
        let out = prioritize_findings(&findings);
        let sevs: Vec<_> = out.iter().map(|f| f.severity.clone()).collect();
        assert_eq!(sevs, vec!["CRITICAL", "IMPORTANT", "MINOR"]);
    }
}
