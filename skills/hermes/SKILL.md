---
name: autodev
description: "AutoDev MVP: automated review → plan → execute → verify pipeline. All tasks run inside Hermes Agent via delegate_task. Rust binaries are optional accelerators."
version: 1.0.0
author: ni9aii
license: MIT
platforms: [linux]
metadata:
  hermes:
    tags: [AutoDev, Pipeline, Review, Code-Quality, CI, Automation, Rust]
    related_skills: [autonomous-ai-agents, plan]
    quick_commands:
      - name: autodev
        description: "Run full AutoDev pipeline on a project"
        example: "/autodev /path/to/project"
---

# AutoDev Pipeline — Agent Skill

This is the skill definition for AutoDev: a self-contained workflow your agent
runs for the review → plan → execute → verify → release cycle. Install it into
your harness, then invoke it and let your agent drive the pipeline with its own
native tools.

## Why AutoDev

Most "vibe coding" stops at a first working draft. AutoDev takes an existing
concept and **cycles it to done** — review → code → test (locally and on CI) →
repeat, until *you* judge the project quality good enough to release. Each loop
tightens the code instead of shipping the lucky first pass, and fixes are
verified by both your test suite and GitHub Actions.

The skill is harness-agnostic: it's `SKILL.md` + `references/`, loadable into
any agent. The bundled Rust scripts are *optional accelerators* for the
mechanical steps — harnesses that don't run them still get the full workflow
through the agent's own tools.

## Source of Truth

This repository (`ni9aii/AutoDev`) is the canonical source for AutoDev pipeline
conventions: paths, invocation, and configuration. Other skill surfaces must
follow what's documented here. This file is **generated** from `SKILL.core.md`
+ `harnesses/<h>.overlay` by `tools/gen.sh`; edit those, not the rendered output.

## Invocation

Load the skill with `/skill autodev` (or `/autodev` if mapped as a quick
command), then provide the project path and phase.

## What This Skill Does

AutoDev is a workflow your agent runs to accelerate the review-fix-release
cycle. In the default agent-native mode it uses only your agent's native tools —
no external binaries required:

- **run-pipeline** — orchestrates the full pipeline (review → aggregate → execute → verify → release)
- **review-aggregator** — collects review findings, deduplicates, classifies as Do Now / Defer
- **ci-check** — checks GitHub Actions CI status and runs local tests

The three Rust binaries above are *optional accelerators* for the mechanical
steps; the skill itself runs end to end with agent-native capabilities.

## Two Modes of Operation

### Agent-native mode (default)

All tasks execute via your agent's native tools:

- Reviews: parallel subagents (4 reviewers) — **each reviewer MUST follow the
  finding format in `references/dev-notes-schema.md`** (`### [SEVERITY]
  Title` headers with `File:`/`Description:` fields); prose-style reports do
  not parse and yield an empty plan
- Simple fixes: read + edit
- Complex fixes: subagents
- Aggregation: `review-aggregator --dev-notes`
- Verification: `ci-check --dev-notes`

No external binaries required. This is the integration target for every harness
surface — it never invokes an external binary, so it works regardless of any
other tool's auth state.

**Verified production patterns (2026-10-23, production tooling):**
- A single AutoDev run can span multiple PRs: first PR merges all "Do Now" findings (6 items), second PR closes specific "Deferred" items (4 items: 2, 3, 6, 7).
- `review-aggregator --carry-over-from` correctly carried unresolved Deferred items from the first plan into the second run — attempt counters increment, items carried 3+ times flagged as WONTFIX candidates.
- The `ci-check` phase MUST run against the actual CI (GitHub Actions) not just local tests — self-hosted runner PATH/cargo-audit issues only surface on the fleet.
- Clean clone verification on the merged `main` is the definitive "done" signal for the pipeline — not the CI run on the feature branch (which can diverge).
- When CI fails on a specific node, reproduce locally on that node via SSH before debugging in CI — faster iteration (tested: e2e test 128s locally on a VPS node vs CI queue time).

### Rust-binary mode (optional accelerator)

If you installed the binaries (`cargo build --release`), `run-pipeline` can
orchestrate the whole pipeline for you:

```bash
# Full pipeline up to execute instructions; stops before verify (resume `verify`)
run-pipeline /path/to/project full --project myproject

# Resume after applying the fixes: local tests + CI check, against the
# pinned run. This is exactly the command `full` prints before it stops.
AUTO_DEV_TIMESTAMP=<run-ts> run-pipeline /path/to/project verify --project myproject --dev-notes-root $DEV_NOTES_ROOT

# Review only
run-pipeline /path/to/project review --project myproject

# Review + plan
run-pipeline /path/to/project plan --project myproject

# Release (pre-flight: clean tree, branch main, CI green on HEAD,
# Cargo.toml version == tag; CHANGELOG.md must contain a `## [X.Y.Z]`
  section — its text becomes the GitHub Release body)
run-pipeline /path/to/project release --release-version v0.6.0
```

## Build (optional)

```bash
cargo build --release
```

Binaries install to `target/release/`. `cargo install --path .` puts
`run-pipeline`, `review-aggregator`, `ci-check` on your `PATH`.

## Project Structure

<!-- STRUCTURE:BEGIN -->
```text
.
├── bin_contract.rs
├── devnotes.rs
├── git.rs
├── github.rs
├── lib.rs
├── log.rs
├── markdown.rs
├── metrics.rs
├── plan.rs
├── process.rs
├── severity.rs
├── test_runner.rs
├── validation.rs
├── bin/
│   ├── ci_check/
│   │   ├── checks.rs
│   │   ├── main.rs
│   │   ├── report.rs
│   ├── review_aggregator/
│   │   ├── findings.rs
│   │   ├── jev.rs
│   │   ├── main.rs
│   │   ├── parse.rs
│   │   ├── plan.rs
│   ├── run_pipeline/
│   │   ├── main.rs
├── aggregator.rs
├── release.rs
├── run_pipeline.rs
├── common/
│   ├── mod.rs
├── gen-structure.sh
├── gen.sh
├── workflows/
│   ├── ci.yml
│   ├── jev-smoke.yml
│   ├── release.yml
├── claude-code/
│   ├── SKILL.md
├── hermes/
│   ├── SKILL.md
├── claude-code.overlay
├── generic.overlay
├── hermes.overlay
├── agents-md-bootstrap.md
├── dev-notes-schema.md
├── git-sync-checklist.md
├── hermes-delegate-task-integration.md
├── iteration-2-patterns.md
├── json-output.md
├── plan-autodev-integration.md
├── reviewer-triage.md
├── rust-conventions.md
├── skill-walkthrough.md
├── troubleshooting.md
├── Cargo.toml
├── SKILL.core.md
├── README.md
├── AGENTS.md
├── install.sh
├── renovate.json
```
<!-- STRUCTURE:END -->

## CI

GitHub Actions builds/tests on an ubuntu + windows matrix
(`cargo test` → `cargo clippy -- -D warnings` → `cargo build --release`);
release binaries are published for Linux only.

## Phases

### `review` — reviewers

**Phase-0 (before launching reviewers):** check the project root for
`AGENTS.md`. If absent, generate it from the template in
`references/agents-md-bootstrap.md` and commit it as the first fix. If
present, read it — its rules override `references/rust-conventions.md`.

Run the four reviewers (code, security, architecture, devops) as **parallel
`delegate_task` subagents** (one at a time if rate limits are tight). Each
reads the sources and writes its report to:

$DEV_NOTES_ROOT/<project>/reviews/<YYYYMMDD_HHMMSS>/<role>-review.md

Finding format per reviewer:

### [CRITICAL] Title
Description. File: `path/to/file.rs`. Line: 42.

Each reviewer loads `references/rust-conventions.md` (the user's Rust quality
bar) and, when present, the project's `AGENTS.md`, and enforces both in
addition to its own role checklist.

### `plan` — aggregation

After all reviewers finish, run the aggregator **once** (not per-reviewer) to
produce a unified plan:

```bash
review-aggregator \
  --dev-notes \
  --project <project-name> \
  --dev-notes-root $DEV_NOTES_ROOT
```

To carry unresolved "Defer to Next Phase" items from the previous run into the
new plan, point `--carry-over-from` at that plan:

```bash
review-aggregator \
  --dev-notes \
  --project <project-name> \
  --dev-notes-root $DEV_NOTES_ROOT \
  --carry-over-from $DEV_NOTES_ROOT/<project>/plans/<prev-ts>-plan.md
```

Carried items appear at the top of the Defer section with an attempt counter;
items carried 3+ times are flagged "⚠️ WONTFIX candidate — requires human
decision". A missing or unparseable file is skipped with a warning.

#### Optional: Jev AI classification (`--jev`)

Add `--jev` to re-classify all findings with Jev (TypeSafe System One) after
the heuristic pass — one batch request per run, ~1 s:

```bash
review-aggregator \
  --dev-notes \
  --project <project-name> \
  --dev-notes-root $DEV_NOTES_ROOT \
  --jev
```

Guarantees (see `docs/jev-classification.md` for details):

- Off by default; without the flag the output is identical to the
  heuristic-only run.
- With the flag, semantically duplicated findings are merged before
  classification: only deterministic candidates (same file or shared title
  tokens) are asked about, one batched request, `duplicate` accepted only
  at confidence ≥ 0.6, first occurrence wins, and every failure keeps
  both findings.
- Any Jev failure (no `TYPESAFE_API_KEY`, network error, low confidence
  < 0.6) keeps the heuristic verdict and marks the item
  `heuristic_fallback`. The pipeline never breaks because of Jev.
- When the pass runs, each plan item records
  `**Classified by:** jev | heuristic_fallback` in the markdown and a
  `classification_source` field in the JSON sidecar. `do_now` stays the
  only consumer-relevant flag.
- Endpoint override: `JEV_BASE_URL=https://openrouter.ai/api` + an
  OpenRouter key uses the OpenRouter-hosted System One endpoint
  (model `jev-latest`, verified working).

Result: a plan in `$DEV_NOTES_ROOT/<project>/plans/<timestamp>-plan.md` with
"Do Now" and "Defer" sections.

With `--dev-notes`, the aggregator auto-resolves the latest
`reviews/<timestamp>/` directory and writes `<timestamp>-plan.md` **only when
no explicit paths are supplied**. If both `--input-dir` and `--output` are
passed, those paths are used verbatim — this is what `run-pipeline` does, so
the plan path it reports is the file that was actually written.

### `execute` — apply fixes

Read the latest plan from `$DEV_NOTES_ROOT/<project>/plans/`. For each fix in the
"Do Now" section:

- **Simple fixes** (≤2 files, ≤20 lines): `read_file` + `patch` directly.
- **Complex fixes**: `delegate_task` subagent.
  Commit after each logical fix (the skill's git-sync handles push on session end).

Before declaring any fix complete, walk the hard rules in
`references/rust-conventions.md` over your own diff.

### `full` — review → plan → execute (then stop)

`full` prints review instructions, aggregates the pre-existing review
reports, and prints the execute instructions. It deliberately **stops before
verify**: verifying the unmodified tree would report a false readiness signal.
Apply the fixes, then resume with the pinned timestamp:

```bash
AUTO_DEV_TIMESTAMP=<run-ts> run-pipeline /path/to/project verify --project myproject
```

`plan` is resume-only in the same sense: it requires review reports to already
exist. If they are missing, it fails with the exact command to run after the
reviewers finish (pin the same timestamp via `AUTO_DEV_TIMESTAMP`).

### `verify` — check

Resume phase for `full` (run it after the fixes are applied, pinned to the
same timestamp) — runs the local test suite and the CI check, and files the
CI report under the dev-notes root it is given:

```bash
AUTO_DEV_TIMESTAMP=<run-ts> run-pipeline /path/to/project verify --project myproject --dev-notes-root $DEV_NOTES_ROOT
```

Or drive the checker directly:

```bash
ci-check <project-path> --dev-notes --project <project-name> --dev-notes-root $DEV_NOTES_ROOT
```

### `release`

Validate version, build release binary, tag, push, create GitHub Release. Ask the
user before pushing to main or creating a release.

## Environment Variables

| Variable | Required | Purpose |
|----------|----------|---------|
| `GITHUB_TOKEN` or `GITHUB_PAT` | For CI check and releases | GitHub API authentication |
| `DEV_NOTES_ROOT` | Optional | Root for `--dev-notes` paths (default: `~/Notes/dev-notes`; overridable via `--dev-notes-root`) |

## dev-notes Integration

When using `--dev-notes` flag, reports are written under `$DEV_NOTES_ROOT`
(default `~/Notes/dev-notes`, overridable via `--dev-notes-root`).

**Artifact path contract (single source of truth — reviewers MUST write to
this exact layout; the aggregator reads it):**

```text
$DEV_NOTES_ROOT/
└── <project>/
    ├── reviews/
    │   └── <YYYYMMDD_HHMMSS>/          ← one timestamped dir per run
    │       ├── code-review.md          ← <role>-review.md, flat inside the dir
    │       ├── security-review.md
    │       ├── architecture-review.md
    │       └── devops-review.md
    ├── plans/
    │   ├── YYYYMMDD_HHMMSS-plan.md     ← human-readable plan
    │   └── YYYYMMDD_HHMMSS-plan.json   ← machine-readable sidecar (prefer for parsing)
    ├── ci-reports/
    │   └── YYYYMMDD_HHMMSS-ci-status.md
    └── metrics/
        └── metrics.jsonl               ← observational per-run metrics (run-pipeline only)
```

Reviewer output files are named `<role>-review.md` (code, security,
architecture, devops) and live directly inside the run's timestamped
directory — never flat under `reviews/`, never with a date-suffixed filename.
The `plan` phase aggregates exactly the latest `<YYYYMMDD_HHMMSS>/`
subdirectory **when paths are auto-resolved**. Explicit `--input-dir` and
`--output` (as passed by `run-pipeline`) always win over that auto-resolution,
and `run-pipeline` verifies the expected plan artifact exists before
reporting success.

## Cost-Efficiency Metrics (observational)

Every successful `run-pipeline` run appends one JSON line to
`$DEV_NOTES_ROOT/<project>/metrics/metrics.jsonl`: the wall-clock time each
executed phase took inside `run-pipeline`, plus three **optional** inputs the
operator can pass when they know them:

```bash
run-pipeline /path/to/project full --project myproject \
  --confirmed-fixes 3 --regressions 1 --cost-usd 0.42
```

| Flag                    | Recorded as                        |
|-------------------------|------------------------------------|
| `--confirmed-fixes <N>` | fixes confirmed after verification |
| `--regressions <N>`     | regressions observed after verification |
| `--cost-usd <FLOAT>`    | approximate cost of the cycle in USD |

Each line derives `net_fixes` (`confirmed − regressions`) and
`net_fixes_per_minute` (from the measured phase time); omitted inputs stay
`null` — numbers are never invented. Record format:
`references/dev-notes-schema.md`.

**Metrics are OBSERVATIONAL.** They exist to accumulate observations across
cycles so a human can judge overall effectiveness. There are **no thresholds,
no gating, no warnings, and no automatic decisions** based on them: nothing
reads the file back, and a run never fails because a metric could not be
recorded. Timings cover only what `run-pipeline` itself executes — review and
fix work happens in the agent, outside the process.

## References

| File | Purpose |
|------|---------|
| `references/skill-walkthrough.md` | Phase-by-phase view of what the skill does |
| `references/hermes-delegate-task-integration.md` | `delegate_task` subagent integration (Hermes) |
| `references/dev-notes-schema.md` | Exact dev-notes layout, artifact paths, finding format |
| `references/json-output.md` | `run-pipeline --json` output contract |
| `references/iteration-2-patterns.md` | Report parser patterns, Do Now/Defer, regression checklist |
| `references/rust-conventions.md` | The user's Rust quality bar: hard rules, style, process — reviewers and executors load this |
| `references/agents-md-bootstrap.md` | Phase-0 AGENTS.md protocol + template for target repos |
| `references/reviewer-triage.md` | Reviewers on cheap/free models: model pinning, load discipline, mandatory triage before execute |
| `references/troubleshooting.md` | FAQ: Claude auth, empty reviews, dev-notes not found |
| `references/git-sync-checklist.md` | Pre/post-work git sync steps |

## Install

This skill is distributed via the repo's `install.sh` (one command, auto-detects
your harness) or by copying the generated `SKILL.md` into your harness's skill
directory (currently: `~/.hermes/skills/autonomous-ai-agents/autodev/ (via git-sync, or copy SKILL.md there)`).