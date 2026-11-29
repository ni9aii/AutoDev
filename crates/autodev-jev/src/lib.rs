//! Optional Jev (TypeSafe System One) classification layer for AutoDev.
//!
//! Wraps the `kunobi-jev` blocking client behind a small typed API:
//! [`classify_batch`] sends all findings in ONE System One request (the
//! state is charged once regardless of question count) and maps answers
//! back by name. Every failure mode — network error, timeout, missing
//! answer, low confidence — degrades to
//! [`ClassificationSource::HeuristicFallback`] instead of propagating:
//! Jev must never break a pipeline run.

use kunobi_jev::blocking::Client;
use kunobi_jev::{choice, Answer, Questions, SystemOneRequest};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Triage decision for a review finding. Mirrors review-aggregator's
/// `Classification` enum (serde names identical for plan.json output).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Fix immediately.
    #[serde(rename = "do_now")]
    DoNow,
    /// Defer to a later pass.
    #[serde(rename = "defer")]
    Defer,
}

/// Who produced the final classification for a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClassificationSource {
    /// Heuristic decided (no --jev, or Jev was not consulted).
    #[serde(rename = "heuristic")]
    Heuristic,
    /// Jev verdict accepted (confidence at or above the gate).
    #[serde(rename = "jev")]
    Jev,
    /// Jev was consulted but its answer was rejected (error, timeout,
    /// confidence below gate) — heuristic verdict kept.
    #[serde(rename = "heuristic_fallback")]
    HeuristicFallback,
}

/// One finding as seen by the classifier.
#[derive(Debug, Clone, Serialize)]
pub struct FindingInput {
    pub severity: String,
    pub title: String,
    pub description: String,
    pub file: Option<String>,
    /// The heuristic's verdict, fed to Jev as a hint it may overturn.
    pub heuristic_hint: Verdict,
}

/// Result for one finding.
#[derive(Debug, Clone)]
pub struct Classification {
    pub verdict: Verdict,
    pub source: ClassificationSource,
    /// Jev confidence for the winning label; `None` when Jev was not
    /// consulted or the answer was discarded.
    pub confidence: Option<f64>,
}

/// Minimum Choice confidence for a Jev verdict to be accepted.
pub const CONFIDENCE_GATE: f64 = 0.6;

const CHOICE_ID: &str = "triage";
const DUP_ID: &str = "dedup";

/// Two findings offered to Jev as a candidate duplicate pair. Reuses
/// [`FindingInput`] so both findings are quoted verbatim in the question.
#[derive(Debug, Clone, Serialize)]
pub struct PairInput {
    pub first: FindingInput,
    pub second: FindingInput,
}

/// Jev's answer about a candidate pair. Any rejection path maps to
/// [`DuplicateVerdict::Distinct`] so both findings survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateVerdict {
    Duplicate,
    Distinct,
}

/// Any `SystemOne` implementation: the real blocking client in production,
/// `FakeSystemOne` in tests. Erased so [`classify_with`] has one shape.
pub trait AskJev: Send + Sync {
    fn ask(&self, request: SystemOneRequest) -> Result<kunobi_jev::SystemOneResult, String>;
}

impl AskJev for Client {
    fn ask(&self, request: SystemOneRequest) -> Result<kunobi_jev::SystemOneResult, String> {
        self.system_one(request).map_err(|e| e.to_string())
    }
}

/// Build a production client from the environment. `TYPESAFE_API_KEY` is
/// required; `JEV_BASE_URL` (optional) overrides the API endpoint — set it
/// to `https://openrouter.ai/api` to use the OpenRouter-hosted SystemOne
/// endpoint with an OpenRouter key. Returns `Err` when the key is missing —
/// callers should treat that as "run without --jev", not as a fatal error.
pub fn client_from_env() -> Result<Arc<dyn AskJev>, String> {
    let builder = Client::builder();
    let client = match std::env::var("JEV_BASE_URL") {
        Ok(url) if !url.is_empty() => builder
            .configure(|b| b.base_url(url))
            .build()
            .map_err(|e| e.to_string())?,
        _ => builder.build().map_err(|e| e.to_string())?,
    };
    Ok(Arc::new(client))
}

/// Classify a batch of findings with Jev, falling back to the heuristic
/// hint for any finding Jev failed to answer confidently. `client` comes
/// from [`client_from_env`] (production) or a `FakeSystemOne` wrapper
/// (tests).
pub fn classify_with(client: &dyn AskJev, findings: &[FindingInput]) -> Vec<Classification> {
    if findings.is_empty() {
        return Vec::new();
    }

    match ask_batch(client, findings) {
        Ok(results) => results,
        // Whole-request failure: every finding falls back to the heuristic.
        Err(e) => {
            eprintln!("autodev-jev: batch request failed ({e}); using heuristic classifications");
            findings
                .iter()
                .map(|f| Classification {
                    verdict: f.heuristic_hint,
                    source: ClassificationSource::HeuristicFallback,
                    confidence: None,
                })
                .collect()
        }
    }
}

fn truncate_desc(desc: &str, max: usize) -> String {
    let compact = desc.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max {
        compact
    } else {
        let cut: String = compact.chars().take(max).collect();
        format!("{cut}...")
    }
}

fn ask_batch(
    client: &dyn AskJev,
    findings: &[FindingInput],
) -> Result<Vec<Classification>, String> {
    // State: one JSON array with every finding and its heuristic hint.
    let state = kunobi_jev::Entry::from_serialize(&findings)
        .map_err(|e| format!("could not serialize findings: {e}"))?;

    // One Choice question per finding, all riding the same request: the
    // state is sent once no matter how many questions ride along. Each
    // question is SELF-CONTAINED (finding data quoted in the text): asking
    // the model to map "finding #N" to an array position in the state
    // misaligns answers in multi-question requests (observed live:
    // answers returned for the wrong findings). The heuristic_hint stays
    // in the question so Jev can disagree with it explicitly.
    let mut questions = Questions::new();
    for (i, f) in findings.iter().enumerate() {
        let file_part = f
            .file
            .as_deref()
            .map(|f| format!(" File: {f}."))
            .unwrap_or_default();
        let question = choice(
            format!(
                "Review finding: [{}] {}.{} {} Should this be fixed now (do_now) or deferred (defer)? \
                 do_now = a real defect that matters: ignoring it causes incorrect behavior, crashes, \\
                 data loss or a security hole. \
                 defer = cosmetic or trivial changes (typos, wording, naming) REGARDLESS of the stated \\
                 severity, refactoring/architecture suggestions, speculative or invasive work. \\
                 Severity labels in reviews are often miscalibrated - judge by the consequence \\
                 described, not by the label. \
                 The heuristic previously classified it as {:?}; disagree when the description warrants it.",
                f.severity,
                f.title,
                file_part,
                truncate_desc(&f.description, 300),
                match f.heuristic_hint {
                    Verdict::DoNow => "do_now",
                    Verdict::Defer => "defer",
                }
            ),
            [
                ("do_now", "real defect that matters, fix now"),
                ("defer", "cosmetic/trivial or invasive, defer"),
            ],
        );
        questions.add(format!("{CHOICE_ID}_{i}"), question);
    }

    let result = client.ask(SystemOneRequest::new(state, questions))?;

    let mut out = Vec::with_capacity(findings.len());
    for (i, finding) in findings.iter().enumerate() {
        let answer = result.answers.get(&format!("{CHOICE_ID}_{i}"));
        let classification = match answer {
            Some(kunobi_jev::Answer::Choice(c)) if c.confidence >= CONFIDENCE_GATE => {
                match c.choice.as_str() {
                    // Only the two labels the question actually offers may
                    // become a confident Jev verdict. An unknown label used
                    // to fall through to "defer" and was recorded as Jev.
                    "do_now" => Classification {
                        verdict: Verdict::DoNow,
                        source: ClassificationSource::Jev,
                        confidence: Some(c.confidence),
                    },
                    "defer" => Classification {
                        verdict: Verdict::Defer,
                        source: ClassificationSource::Jev,
                        confidence: Some(c.confidence),
                    },
                    _ => Classification {
                        verdict: finding.heuristic_hint,
                        source: ClassificationSource::HeuristicFallback,
                        confidence: Some(c.confidence),
                    },
                }
            }
            Some(kunobi_jev::Answer::Choice(c)) => Classification {
                verdict: finding.heuristic_hint,
                source: ClassificationSource::HeuristicFallback,
                confidence: Some(c.confidence),
            },
            // Wrong answer type or missing answer: fall back per finding.
            _ => Classification {
                verdict: finding.heuristic_hint,
                source: ClassificationSource::HeuristicFallback,
                confidence: None,
            },
        };
        out.push(classification);
    }
    Ok(out)
}

fn describe_pair_input(input: &FindingInput, label: &str) -> String {
    let file_part = input
        .file
        .as_deref()
        .map(|f| format!(" File: {f}."))
        .unwrap_or_default();
    format!(
        "{label}: [{}] {}.{} Description: {}",
        input.severity,
        input.title,
        file_part,
        truncate_desc(&input.description, 300)
    )
}

fn ask_pairs(client: &dyn AskJev, pairs: &[PairInput]) -> Result<Vec<DuplicateVerdict>, String> {
    let state = kunobi_jev::Entry::from_serialize(&pairs)
        .map_err(|e| format!("could not serialize pairs: {e}"))?;

    // ONE request for all candidate pairs. Each question is self-contained:
    // both findings are quoted in the text, never referenced by position —
    // positional questions misalign answers in multi-question batches.
    let mut questions = Questions::new();
    for (i, pair) in pairs.iter().enumerate() {
        let question = choice(
            format!(
                "Two code-review findings are shown below. Are they the SAME underlying defect? \
                 Answer duplicate only if both describe the same defect in the same place. \
                 Answer distinct if they are different problems, even when they touch the same file. \
                 {}\n{}\nChoose duplicate or distinct.",
                describe_pair_input(&pair.first, "Finding A"),
                describe_pair_input(&pair.second, "Finding B")
            ),
            [
                ("duplicate", "same underlying defect, same place"),
                ("distinct", "different problems"),
            ],
        );
        questions.add(format!("{DUP_ID}_{i}"), question);
    }

    let result = client.ask(SystemOneRequest::new(state, questions))?;
    Ok(pairs
        .iter()
        .enumerate()
        .map(|(i, _)| {
            match result.answers.get(&format!("{DUP_ID}_{i}")) {
                Some(Answer::Choice(c)) => {
                    if c.choice == "duplicate" && c.confidence >= CONFIDENCE_GATE {
                        DuplicateVerdict::Duplicate
                    } else {
                        DuplicateVerdict::Distinct
                    }
                }
                // Missing answer or wrong answer type: keep both findings.
                _ => DuplicateVerdict::Distinct,
            }
        })
        .collect())
}

/// Ask Jev whether each candidate pair is the same finding. Every failure
/// mode (transport error, low confidence, unknown answer) fails open to
/// [`DuplicateVerdict::Distinct`], so no finding can be lost because Jev is
/// unavailable. One batched request regardless of pair count.
pub fn compare_pairs_with(client: &dyn AskJev, pairs: &[PairInput]) -> Vec<DuplicateVerdict> {
    if pairs.is_empty() {
        return Vec::new();
    }
    match ask_pairs(client, pairs) {
        Ok(verdicts) => verdicts,
        Err(e) => {
            eprintln!("autodev-jev: pair request failed ({e}); keeping both findings");
            vec![DuplicateVerdict::Distinct; pairs.len()]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kunobi_jev::testing::FakeSystemOne;
    use std::sync::Mutex;

    struct FakeAsk {
        inner: FakeSystemOne,
    }

    impl AskJev for FakeAsk {
        fn ask(&self, request: SystemOneRequest) -> Result<kunobi_jev::SystemOneResult, String> {
            // FakeSystemOne implements the async SystemOne trait; drive the
            // future on a tiny runtime.
            tokio::runtime::Builder::new_current_thread()
                .build()
                .map_err(|e| e.to_string())?
                .block_on(kunobi_jev::SystemOne::ask(&self.inner, request))
                .map_err(|e| e.to_string())
        }
    }

    fn scripted(labels: Vec<(String, String, f64)>) -> FakeAsk {
        let mut f = FakeSystemOne::new();
        for (name, label, confidence) in labels {
            f = f.choice(name, label, confidence);
        }
        FakeAsk { inner: f }
    }

    fn finding(title: &str, hint: Verdict) -> FindingInput {
        FindingInput {
            severity: "CRITICAL".into(),
            title: title.into(),
            description: "SQL injection in query".into(),
            file: Some("src/db.rs".into()),
            heuristic_hint: hint,
        }
    }

    #[test]
    fn jev_agreement_is_accepted() {
        let fake = scripted(vec![("triage_0".into(), "do_now".into(), 0.9)]);
        let findings = vec![finding("SQL injection", Verdict::DoNow)];
        let out = classify_with(&fake, &findings);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].verdict, Verdict::DoNow);
        assert_eq!(out[0].source, ClassificationSource::Jev);
        assert_eq!(out[0].confidence, Some(0.9));
    }

    #[test]
    fn jev_disagreement_is_accepted_when_confident() {
        let fake = scripted(vec![("triage_0".into(), "defer".into(), 0.85)]);
        let findings = vec![finding("needs refactor", Verdict::DoNow)];
        let out = classify_with(&fake, &findings);
        assert_eq!(out[0].verdict, Verdict::Defer);
        assert_eq!(out[0].source, ClassificationSource::Jev);
    }

    #[test]
    fn low_confidence_falls_back_to_heuristic() {
        let fake = scripted(vec![("triage_0".into(), "defer".into(), 0.4)]);
        let findings = vec![finding("SQL injection", Verdict::DoNow)];
        let out = classify_with(&fake, &findings);
        assert_eq!(out[0].verdict, Verdict::DoNow);
        assert_eq!(out[0].source, ClassificationSource::HeuristicFallback);
        assert_eq!(out[0].confidence, Some(0.4));
    }

    #[test]
    fn missing_answer_falls_back_per_finding() {
        // A real server may omit answers; FakeSystemOne refuses the whole
        // request instead, so this scenario is covered by the partial-
        // answer path in ask_batch (wrong-type branch) — exercised here via
        // a raw unknown answer for triage_1.
        use kunobi_jev::Answer;
        let base = FakeSystemOne::new()
            .choice("triage_0", "do_now", 0.9)
            .answer(
                "triage_1",
                Answer::Unknown(serde_json::json!({"type": "mystery"})),
            );
        let fake = FakeAsk { inner: base };
        let findings = vec![finding("a", Verdict::Defer), finding("b", Verdict::DoNow)];
        let out = classify_with(&fake, &findings);
        assert_eq!(out[0].source, ClassificationSource::Jev);
        assert_eq!(out[1].source, ClassificationSource::HeuristicFallback);
        assert_eq!(out[1].verdict, Verdict::DoNow);
        assert_eq!(out[1].confidence, None);
    }

    #[test]
    fn unknown_choice_label_never_becomes_confident_defer() {
        use kunobi_jev::Answer;
        let base = FakeSystemOne::new().answer(
            "triage_0",
            Answer::Choice(kunobi_jev::ChoiceAnswer {
                choice: "maybe".into(),
                confidence: 0.95,
                probabilities: Default::default(),
            }),
        );
        let fake = FakeAsk { inner: base };
        let findings = vec![finding("needs refactor", Verdict::DoNow)];
        let out = classify_with(&fake, &findings);
        assert_eq!(
            out[0].verdict,
            Verdict::DoNow,
            "heuristic hint must survive"
        );
        assert_eq!(out[0].source, ClassificationSource::HeuristicFallback);
    }

    #[test]
    fn request_error_falls_back_for_all() {
        struct Broken;
        impl AskJev for Broken {
            fn ask(
                &self,
                _request: SystemOneRequest,
            ) -> Result<kunobi_jev::SystemOneResult, String> {
                Err("connection refused".into())
            }
        }
        let findings = vec![finding("a", Verdict::DoNow), finding("b", Verdict::Defer)];
        let out = classify_with(&Broken, &findings);
        assert_eq!(out.len(), 2);
        assert!(out
            .iter()
            .all(|c| c.source == ClassificationSource::HeuristicFallback));
        assert_eq!(out[0].verdict, Verdict::DoNow);
        assert_eq!(out[1].verdict, Verdict::Defer);
    }

    #[test]
    fn empty_batch_is_empty() {
        let fake = scripted(vec![]);
        let out = classify_with(&fake, &[]);
        assert!(out.is_empty());
    }

    #[test]
    fn all_findings_ride_one_request() {
        let fake = scripted(vec![
            ("triage_0".into(), "do_now".into(), 0.9),
            ("triage_1".into(), "defer".into(), 0.9),
            ("triage_2".into(), "do_now".into(), 0.9),
        ]);
        let findings: Vec<_> = (0..3)
            .map(|i| finding(&format!("f{i}"), Verdict::Defer))
            .collect();
        let out = classify_with(&fake, &findings);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1].verdict, Verdict::Defer);
        assert_eq!(out[2].verdict, Verdict::DoNow);
    }

    fn pair_for(title_a: &str, title_b: &str) -> PairInput {
        let mut first = finding(title_a, Verdict::DoNow);
        let mut second = finding(title_b, Verdict::DoNow);
        first.description = "SQL injection via unsanitized query".into();
        second.description = "Untrusted input reaches SQL query".into();
        PairInput { first, second }
    }

    #[test]
    fn confident_duplicate_is_detected() {
        let fake = scripted(vec![("dedup_0".into(), "duplicate".into(), 0.9)]);
        let pairs = vec![pair_for("SQL injection", "Unsanitized SQL query")];
        assert_eq!(
            compare_pairs_with(&fake, &pairs),
            vec![DuplicateVerdict::Duplicate]
        );
    }

    #[test]
    fn low_confidence_keeps_both() {
        let fake = scripted(vec![("dedup_0".into(), "duplicate".into(), 0.4)]);
        let pairs = vec![pair_for("SQL injection", "Unsanitized SQL query")];
        assert_eq!(
            compare_pairs_with(&fake, &pairs),
            vec![DuplicateVerdict::Distinct]
        );
    }

    #[test]
    fn unknown_answer_keeps_both() {
        use kunobi_jev::Answer;
        let base = FakeSystemOne::new().answer(
            "dedup_0",
            Answer::Unknown(serde_json::json!({"type": "mystery"})),
        );
        let fake = FakeAsk { inner: base };
        let pairs = vec![pair_for("SQL injection", "Unsanitized SQL query")];
        assert_eq!(
            compare_pairs_with(&fake, &pairs),
            vec![DuplicateVerdict::Distinct]
        );
    }

    #[test]
    fn request_error_keeps_all_pairs() {
        struct Broken;
        impl AskJev for Broken {
            fn ask(
                &self,
                _request: SystemOneRequest,
            ) -> Result<kunobi_jev::SystemOneResult, String> {
                Err("connection refused".into())
            }
        }
        let pairs = vec![pair_for("a", "b"), pair_for("c", "d")];
        assert_eq!(
            compare_pairs_with(&Broken, &pairs),
            vec![DuplicateVerdict::Distinct, DuplicateVerdict::Distinct]
        );
    }

    #[test]
    fn empty_pairs_send_no_request() {
        let fake = scripted(vec![]);
        assert!(compare_pairs_with(&fake, &[]).is_empty());
        assert!(fake.inner.requests().is_empty());
    }

    #[test]
    fn pair_questions_are_self_contained_in_one_request() {
        let fake = scripted(vec![
            ("dedup_0".into(), "duplicate".into(), 0.9),
            ("dedup_1".into(), "distinct".into(), 0.9),
        ]);
        let pairs = vec![
            pair_for("alpha defect", "beta defect"),
            pair_for("gamma defect", "delta defect"),
        ];
        let verdicts = compare_pairs_with(&fake, &pairs);
        assert_eq!(
            verdicts,
            vec![DuplicateVerdict::Duplicate, DuplicateVerdict::Distinct]
        );
        let requests = fake.inner.requests();
        assert_eq!(requests.len(), 1);
        let body = serde_json::to_string(&requests[0]).unwrap_or_default();
        assert!(body.contains("alpha defect"));
        assert!(body.contains("delta defect"));
    }

    // Keep Mutex import used if the fake wrapper grows shared state.
    #[allow(dead_code)]
    type Unused = Mutex<()>;
}
