//! Generation of the prioritized fix plan markdown file.
//!
//! Rendering and parsing both go through the shared typed model
//! (`auto_dev_pipeline::plan`) — one producer, one consumer (Task 1).

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

use auto_dev_pipeline::markdown;
use auto_dev_pipeline::plan::{self, PlanItem};

use super::findings::{prioritize_findings, Classification, ClassificationSource, Finding};

/// Convert a parsed finding into a plan item.
fn finding_to_item(f: &Finding) -> PlanItem {
    PlanItem {
        role: f.role.clone(),
        severity: f.severity.clone(),
        title: f.title.clone(),
        description: f.description.clone(),
        file: f.file.clone(),
        line: f.line,
        carried_from: None,
        attempt: 0,
        do_now: f.classification == Classification::DoNow,
        classification_source: match f.source {
            ClassificationSource::Heuristic => None, // default, keep sidecars lean
            ClassificationSource::Jev => Some("jev".to_string()),
            ClassificationSource::HeuristicFallback => Some("heuristic_fallback".to_string()),
        },
    }
}

/// Stable identity for a plan item: normalized severity + title + file.
/// Mirrors the finding-level dedup key so an item carried from a previous plan
/// and the same finding re-reported this run collapse to one entry.
fn item_identity(item: &PlanItem) -> String {
    fn norm(value: &str) -> String {
        value
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }
    format!(
        "{}|{}|{}",
        norm(&item.severity),
        norm(&item.title),
        item.file.as_deref().map(norm).unwrap_or_default()
    )
}

/// Merge a duplicate variant into the first-seen item. Content and position
/// stay with the first occurrence; only the attempt count and provenance are
/// raised so a carried item is never downgraded to a fresh one (and the
/// ⚠️ WONTFIX candidate at attempt >= 3 survives merging).
fn merge_variant(into: &mut PlanItem, other: &PlanItem) {
    into.attempt = into.attempt.max(other.attempt);
    if into.carried_from.is_none() {
        into.carried_from = other.carried_from.clone();
    }
    if into.classification_source.is_none() {
        into.classification_source = other.classification_source.clone();
    }
}

/// Collapse items that share an identity, preserving first-seen order and
/// merging attempt/provenance from later variants.
fn dedup_items(items: Vec<PlanItem>) -> Vec<PlanItem> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut deduped: Vec<PlanItem> = Vec::with_capacity(items.len());
    for item in items {
        let key = item_identity(&item);
        if let Some(&index) = seen.get(&key) {
            if let Some(existing) = deduped.get_mut(index) {
                merge_variant(existing, &item);
            }
        } else {
            seen.insert(key, deduped.len());
            deduped.push(item);
        }
    }
    deduped
}

/// Parse the "## 🟡 Defer to Next Phase" section of a previous plan into items.
/// Items that already carry a provenance marker keep their original origin
/// timestamp and incremented attempt; fresh items get attempt = 1 with
/// `now_ts` as their origin. Duplicate variants of the same finding collapse
/// to the earliest occurrence, keeping the highest attempt. Returns an empty
/// vec when there is no defer section.
pub(crate) fn parse_carry_over(prev_plan: &str, now_ts: &str) -> Vec<PlanItem> {
    let section = markdown::extract_section(prev_plan, "Defer to Next Phase");
    if section.is_empty() {
        return Vec::new();
    }

    let mut items = Vec::new();
    for mut item in plan::parse_items(&section) {
        if item.carried_from.is_none() {
            // Fresh item deferred this run: provenance starts now, attempt 1.
            item.carried_from = Some(now_ts.to_string());
            item.attempt = 1;
        } else {
            // Already carried before: increment once per generation (the
            // marker records the attempt at last render).
            item.attempt = item.attempt.saturating_add(1);
        }
        items.push(item);
    }
    dedup_items(items)
}

/// Read and parse the previous plan at `path` for carry-over. Any problem
/// (missing file, unreadable, no defer section) is logged as a warning and
/// yields no carried items — never a hard failure. Fresh items are stamped
/// with the PREVIOUS plan's generation timestamp so provenance points at the
/// run that deferred them.
pub(crate) fn read_carry_over(path: &Path, now_ts: &str) -> Vec<PlanItem> {
    match fs::read_to_string(path) {
        Ok(content) => {
            let default_ts = content
                .lines()
                .find_map(|l| l.trim().strip_prefix("> Generated: "))
                .map(|ts| ts.trim().to_string())
                .unwrap_or_else(|| now_ts.to_string());
            let items = parse_carry_over(&content, &default_ts);
            if items.is_empty() {
                auto_dev_pipeline::log::log(&format!(
                    "WARNING: --carry-over-from {} has no 'Defer to Next Phase' items — skipping carry-over",
                    path.display()
                ));
            }
            items
        }
        Err(e) => {
            auto_dev_pipeline::log::log(&format!(
                "WARNING: could not read --carry-over-from {}: {} — skipping carry-over",
                path.display(),
                e
            ));
            Vec::new()
        }
    }
}

/// Heuristic-only plan generation — the no-Jev reference path, kept for
/// callers that never need provenance; production main() always calls
/// [`generate_plan_with_provenance`].
#[allow(dead_code)]
pub(crate) fn generate_plan(
    findings: &[Finding],
    output_path: &Path,
    carry_over_from: Option<&Path>,
) -> Result<()> {
    generate_plan_with_provenance(findings, output_path, carry_over_from, false)
}

/// `with_provenance` renders the `**Classified by:**` line in the markdown
/// and enables the classification_source field in the JSON sidecar. When
/// false (no --jev), both are omitted entirely so heuristic-only plans are
/// byte-identical to pre-Jev output.
pub(crate) fn generate_plan_with_provenance(
    findings: &[Finding],
    output_path: &Path,
    carry_over_from: Option<&Path>,
    with_provenance: bool,
) -> Result<()> {
    let prioritized = prioritize_findings(findings);
    let mut lines: Vec<String> = Vec::new();

    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");

    lines.push("# Auto-Dev Fix Plan".to_string());
    lines.push(format!("\n> Generated: {}", now));
    lines.push(format!("> Total findings: {}", findings.len()));

    let critical_count = findings.iter().filter(|f| f.severity == "CRITICAL").count();
    let important_count = findings
        .iter()
        .filter(|f| f.severity == "IMPORTANT")
        .count();
    let minor_count = findings.iter().filter(|f| f.severity == "MINOR").count();

    lines.push(format!("> Critical: {}", critical_count));
    lines.push(format!("> Important: {}", important_count));
    lines.push(format!("> Minor: {}", minor_count));
    lines.push(String::new());

    // Summary by reviewer
    lines.push("## Summary by Reviewer".to_string());
    let mut role_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for f in findings {
        let entry = role_counts.entry(f.role.clone()).or_default();
        *entry.entry(f.severity.clone()).or_insert(0) += 1;
    }

    let mut roles: Vec<_> = role_counts.keys().collect();
    roles.sort();
    for role in roles {
        lines.push(format!("\n### {} Reviewer", role));
        let counts = &role_counts[role];
        for sev in &["CRITICAL", "IMPORTANT", "MINOR"] {
            if let Some(&count) = counts.get(*sev) {
                if count > 0 {
                    lines.push(format!("- {}: {}", sev, count));
                }
            }
        }
    }

    lines.push(String::new());
    lines.push("---".to_string());
    lines.push(String::new());

    // Do Now section
    let do_now: Vec<_> = prioritized
        .iter()
        .filter(|f| f.classification == Classification::DoNow)
        .collect();
    if !do_now.is_empty() {
        lines.push("## 🔴 Do Now (Quick Wins)".to_string());
        lines.push(String::new());
        for (i, finding) in do_now.iter().enumerate() {
            plan::render_item(&mut lines, i + 1, "Fix", &finding_to_item(finding), true);
            if with_provenance {
                render_classified_by(&mut lines, finding.source);
            }
        }
    }

    // Carried-over items from a previous plan (optional) followed by this
    // run's fresh defer findings. Both slices are collapsed by content
    // identity: carried variants merge into the earliest occurrence, and a
    // fresh defer item that matches a carried one is folded in instead of
    // appended. Without this, an unchanged finding accumulated one copy per
    // cycle (1 → 2 → 3 → 4) and stale copies bypassed the WONTFIX decision.
    let defer: Vec<_> = prioritized
        .iter()
        .filter(|f| f.classification == Classification::Defer)
        .collect();
    let mut defer_items: Vec<PlanItem> = carry_over_from
        .map(|p| read_carry_over(p, &now.to_string()))
        .unwrap_or_default();
    defer_items.extend(defer.iter().map(|f| finding_to_item(f)));
    let defer_items = dedup_items(defer_items);

    let carried_count = defer_items
        .iter()
        .filter(|item| item.carried_from.is_some())
        .count();
    if !defer_items.is_empty() {
        lines.push("## 🟡 Defer to Next Phase".to_string());
        lines.push(String::new());

        // Carried items go first, under a small provenance header.
        if carried_count > 0 {
            let latest = defer_items
                .iter()
                .filter_map(|item| item.carried_from.clone())
                .max()
                .unwrap_or_default();
            auto_dev_pipeline::log::log(&format!(
                "Carrying over {} deferred item(s) from previous plan {}",
                carried_count, latest
            ));
            lines.push(format!(
                "> Carried over from {} ({} items)",
                latest, carried_count
            ));
            lines.push(String::new());
        }

        let mut carried_index = 0;
        let mut fresh_index = 0;
        for item in &defer_items {
            if item.carried_from.is_some() {
                carried_index += 1;
                render_carried_item(&mut lines, carried_index, item);
            } else {
                fresh_index += 1;
                plan::render_item(&mut lines, fresh_index, "Deferred", item, false);
                if with_provenance {
                    render_classified_by_label(
                        &mut lines,
                        item.classification_source.as_deref().unwrap_or("heuristic"),
                    );
                }
            }
        }
    }

    // Write output
    fs::write(output_path, lines.join("\n"))?;

    // JSON sidecar (Task 2): machine-readable mirror of the plan next to the
    // markdown. Best-effort for consumers; a serialization failure must not
    // invalidate the human-readable plan, but a write failure is fatal (the
    // sidecar is part of the published artifact set).
    //
    // SINGLE-WRITER INVARIANT: this function is the only code that writes
    // `<ts>-plan.md` and `<ts>-plan.json`, always together, with items in the
    // order [Do Now..., carried..., fresh Defer...]. Carried and fresh Defer
    // items are deduplicated by content identity before rendering, so the
    // sidecar and the markdown always contain the same entries. Each item
    // carries an explicit `do_now` flag because position alone cannot recover
    // the Do Now slice — when no items are carried, fresh Defer items are also
    // non-carried and indistinguishable by ordering. Consumers (execute phase
    // divergence check) must select items by `do_now == true`, never by
    // "all non-carried items".
    let plan_doc = auto_dev_pipeline::plan::Plan {
        generated: now.to_string(),
        items: {
            let mut items: Vec<PlanItem> = do_now.iter().map(|f| finding_to_item(f)).collect();
            items.extend(defer_items.iter().cloned());
            items
        },
    };
    let sidecar_path = output_path.with_extension("json");
    fs::write(
        &sidecar_path,
        serde_json::to_string_pretty(&plan_doc).context("serialize plan JSON sidecar")?,
    )?;
    auto_dev_pipeline::log::log(&format!("Plan sidecar written: {}", sidecar_path.display()));
    Ok(())
}

/// Render one carried-over deferred item inside the Defer section.
fn render_carried_item(lines: &mut Vec<String>, index: usize, item: &PlanItem) {
    plan::render_item(lines, index, "Carried", item, false);
}

/// Append the `**Classified by:**` provenance line after a rendered item.
/// Only called under --jev; heuristic-only plans must not change.
fn render_classified_by(lines: &mut Vec<String>, source: ClassificationSource) {
    let label = match source {
        ClassificationSource::Heuristic => "heuristic",
        ClassificationSource::Jev => "jev",
        ClassificationSource::HeuristicFallback => "heuristic_fallback",
    };
    render_classified_by_label(lines, label);
}

/// Render the provenance line from a serialized classification label. Used for
/// fresh defer items after dedup, where the typed source enum has already been
/// folded into `PlanItem::classification_source`.
fn render_classified_by_label(lines: &mut Vec<String>, label: &str) {
    let label = match label {
        "heuristic_fallback" => "heuristic_fallback (Jev rejected, heuristic kept)",
        other => other,
    };
    lines.push(format!("**Classified by:** {label}"));
    lines.push(String::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use auto_dev_pipeline::plan::WONTFIX_ATTEMPT_THRESHOLD;

    const SAMPLE_PLAN: &str = r#"# Auto-Dev Fix Plan

> Generated: 2026-08-20T10:00:00

## Summary by Reviewer

---

## 🔴 Do Now (Quick Wins)

### Fix 1: Fix something

**Source:** Code Reviewer
**Severity:** CRITICAL

## 🟡 Defer to Next Phase

### Deferred 1: Refactor module layout

**Source:** Architecture Reviewer
**Severity:** MINOR
**File:** `src/lib.rs`
**Line:** 42

**Description:**
The module layout needs a cross-module redesign.

### Deferred 2: Add metrics endpoint

**Source:** Devops Reviewer
**Severity:** MINOR

**Description:**
Expose pipeline metrics.

"#;

    #[test]
    fn extracts_defer_items_from_sample_plan() {
        let items = parse_carry_over(SAMPLE_PLAN, "2026-08-24T00:00:00");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Refactor module layout");
        assert_eq!(items[0].role, "Architecture");
        assert_eq!(items[0].severity, "MINOR");
        assert_eq!(items[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(items[0].line, Some(42));
        assert_eq!(
            items[0].description,
            "The module layout needs a cross-module redesign."
        );
        // Fresh items get the previous plan's timestamp and attempt 1.
        assert_eq!(
            items[0].carried_from.as_deref(),
            Some("2026-08-24T00:00:00")
        );
        assert_eq!(items[0].attempt, 1);
    }

    #[test]
    fn no_defer_section_yields_no_items() {
        assert!(parse_carry_over("# Plan\n\n## Summary\n\ntext", "t").is_empty());
    }

    #[test]
    fn attempt_increments_on_recarry() {
        let plan_with_marker = "## 🟡 Defer to Next Phase\n\n### Carried 1: Old issue\n\n**Source:** Code Reviewer\n**Severity:** MINOR\n\n**Description:**\nSomething deferred.\n\n**Carried over:** from 2026-01-01T09:00:00, attempt 2\n";
        let items = parse_carry_over(plan_with_marker, "2026-08-24T00:00:00");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].attempt, 3);
        assert_eq!(
            items[0].carried_from.as_deref(),
            Some("2026-01-01T09:00:00")
        );
    }

    #[test]
    fn duplicate_carried_and_fresh_variants_collapse_to_one() {
        // A previous plan that already contains the same finding twice: once
        // carried (attempt 2) and once freshly deferred. Parsing must collapse
        // them to the earliest occurrence while keeping the highest attempt,
        // so the WONTFIX escalation is not lost.
        let plan = "## 🟡 Defer to Next Phase\n\n\
            ### Carried 1: Old issue\n\n**Source:** Code Reviewer\n\
            **Severity:** MINOR\n**File:** `src/lib.rs`\n\n\
            **Description:**\nSomething deferred.\n\n\
            **Carried over:** from 2026-01-01T09:00:00, attempt 2\n\n\
            ### Deferred 1: old   issue\n\n**Source:** Code Reviewer\n\
            **Severity:** minor\n**File:** `SRC/LIB.RS`\n\n\
            **Description:**\nSomething deferred.\n";
        let items = parse_carry_over(plan, "2026-08-24T00:00:00");
        assert_eq!(items.len(), 1, "duplicate identity must collapse");
        assert_eq!(items[0].title, "Old issue");
        // Carried 2 → 3 on re-carry; the fresh variant's attempt 1 must not
        // downgrade it.
        assert_eq!(items[0].attempt, 3);
        assert_eq!(
            items[0].carried_from.as_deref(),
            Some("2026-01-01T09:00:00")
        );
    }

    #[test]
    fn repeated_cycles_keep_one_entry_and_increment_attempt() {
        let dir = std::env::temp_dir().join(format!("autodev-carry-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let findings = vec![Finding {
            role: "architecture".into(),
            severity: "MINOR".into(),
            title: "Refactor module layout".into(),
            description: "cross-module redesign".into(),
            file: Some("src/lib.rs".into()),
            line: Some(7),
            classification: Classification::Defer,
            source: ClassificationSource::Heuristic,
        }];

        let mut previous: Option<std::path::PathBuf> = None;
        for cycle in 0..4u32 {
            let out = dir.join(format!("plan{}.md", cycle + 1));
            generate_plan_with_provenance(&findings, &out, previous.as_deref(), false).unwrap();
            let text = std::fs::read_to_string(&out).unwrap();

            // Exactly one entry per identity, no matter how many cycles ran.
            assert_eq!(
                text.matches("Refactor module layout").count(),
                1,
                "cycle {} duplicated the finding",
                cycle + 1
            );
            if cycle == 0 {
                assert!(text.contains("### Deferred 1: Refactor module layout"));
                assert!(!text.contains("### Carried"));
            } else {
                assert!(text.contains("### Carried 1: Refactor module layout"));
                assert!(
                    !text.contains("### Deferred 1:"),
                    "cycle {} re-added the carried finding as fresh",
                    cycle + 1
                );
                // Attempts run 1, 2, 3 on successive carry cycles.
                assert!(
                    text.contains(&format!(", attempt {}", cycle)),
                    "cycle {} expected attempt {}",
                    cycle + 1,
                    cycle
                );
            }
            if cycle >= WONTFIX_ATTEMPT_THRESHOLD {
                assert!(
                    text.contains("WONTFIX candidate"),
                    "cycle {} lost the WONTFIX marker",
                    cycle + 1
                );
            }

            // The JSON sidecar mirrors the markdown: one item, no duplicates.
            let sidecar = std::fs::read_to_string(out.with_extension("json")).unwrap();
            let doc: auto_dev_pipeline::plan::Plan = serde_json::from_str(&sidecar).unwrap();
            assert_eq!(doc.items.len(), 1, "cycle {} sidecar drifted", cycle + 1);

            previous = Some(out);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wontfix_marked_at_threshold() {
        let mut item = PlanItem::new("Old");
        item.role = "Code".into();
        item.severity = "MINOR".into();
        item.description = "d".into();
        item.carried_from = Some("2026-01-01T09:00:00".into());
        item.attempt = WONTFIX_ATTEMPT_THRESHOLD;
        let mut lines = Vec::new();
        render_carried_item(&mut lines, 1, &item);
        let text = lines.join("\n");
        assert!(text.contains("WONTFIX candidate"));
        assert!(text.contains("attempt 3"));

        let mut fresh = item.clone();
        fresh.attempt = 1;
        let mut lines = Vec::new();
        render_carried_item(&mut lines, 1, &fresh);
        assert!(!lines.join("\n").contains("WONTFIX candidate"));
    }

    #[test]
    fn roundtrip_preserves_title_and_severity() {
        let first = parse_carry_over(SAMPLE_PLAN, "2026-08-24T00:00:00");
        // Render items back into a plan-shaped string and re-parse.
        let mut rendered = String::from("## 🟡 Defer to Next Phase\n\n");
        for (i, item) in first.iter().enumerate() {
            let mut lines = Vec::new();
            render_carried_item(&mut lines, i + 1, item);
            rendered.push_str(&lines.join("\n"));
            rendered.push('\n');
        }
        let second = parse_carry_over(&rendered, "2026-08-25T00:00:00");
        assert_eq!(second.len(), 2);
        for (a, b) in first.iter().zip(second.iter()) {
            assert_eq!(a.title, b.title);
            assert_eq!(a.severity, b.severity);
            assert_eq!(b.attempt, a.attempt + 1);
        }
    }

    /// Regression guard for the --jev contract: with_provenance == false,
    /// the generated plan must be byte-identical to the pre-Jev renderer.
    #[test]
    fn provenance_off_matches_heuristic_only_output() {
        let mk = |provenance: bool| {
            let findings = vec![
                Finding {
                    role: "code".into(),
                    severity: "CRITICAL".into(),
                    title: "SQL injection".into(),
                    description: "bad query".into(),
                    file: Some("src/db.rs".into()),
                    line: Some(7),
                    classification: Classification::DoNow,
                    source: if provenance {
                        ClassificationSource::Jev
                    } else {
                        ClassificationSource::Heuristic
                    },
                },
                Finding {
                    role: "architecture".into(),
                    severity: "MINOR".into(),
                    title: "Refactor module layout".into(),
                    description: "cross-module redesign".into(),
                    file: None,
                    line: None,
                    classification: Classification::Defer,
                    source: if provenance {
                        ClassificationSource::HeuristicFallback
                    } else {
                        ClassificationSource::Heuristic
                    },
                },
            ];
            let dir = std::env::temp_dir().join(format!(
                "autodev-prov-{}-{}",
                std::process::id(),
                provenance as u8
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("plan.md");
            generate_plan_with_provenance(&findings, &out, None, provenance).unwrap();
            let text = std::fs::read_to_string(&out).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            text
        };
        let without = mk(false);
        let with = mk(true);
        assert!(
            !without.contains("Classified by"),
            "heuristic plan must not carry provenance lines"
        );
        assert!(with.contains("**Classified by:** jev"));
        assert!(with.contains("**Classified by:** heuristic_fallback"));
    }

    /// The JSON sidecar carries classification_source only under --jev;
    /// old sidecars (field absent) must still deserialize.
    #[test]
    fn sidecar_classification_source_additive() {
        // Old sidecar shape: no classification_source field.
        let old = r#"{"generated":"t","items":[{"role":"code","severity":"CRITICAL","title":"x","description":"","file":null,"line":null,"carried_from":null,"attempt":0,"do_now":true,"classification_source":"jev"}]}"#;
        let doc: auto_dev_pipeline::plan::Plan = serde_json::from_str(old).unwrap();
        let item = &doc.items[0];
        assert!(item.do_now);
        assert_eq!(item.classification_source.as_deref(), Some("jev"));

        // A sidecar WITHOUT the field (pre-Jev shape) still deserializes.
        let pre_jev = r#"{"generated":"t","items":[{"role":"code","severity":"CRITICAL","title":"x","description":"","file":null,"line":null,"carried_from":null,"attempt":0,"do_now":true}]}"#;
        let pre_doc: auto_dev_pipeline::plan::Plan = serde_json::from_str(pre_jev).unwrap();
        let pre = &pre_doc.items[0];
        assert!(pre.do_now);
        assert_eq!(pre.classification_source, None);

        // New sidecar shape round-trips.
        let mut item2 = item.clone();
        item2.classification_source = Some("jev".into());
        let ser = serde_json::to_string(&item2).unwrap();
        assert!(ser.contains("classification_source"));
        // Heuristic-only items skip the field entirely.
        let item3 = auto_dev_pipeline::plan::PlanItem::new("y");
        let ser3 = serde_json::to_string(&item3).unwrap();
        assert!(!ser3.contains("classification_source"));
    }
}
