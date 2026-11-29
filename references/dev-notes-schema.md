# dev-notes Schema

AutoDev stores all intermediate artifacts under a *dev-notes root*. This
document specifies the exact layout, file names, and finding format so you can
generate or consume them from your own tooling.

## Root resolution

The root is resolved in this order:

1. `--dev-notes-root <path>` (CLI flag)
2. `DEV_NOTES_ROOT` environment variable
3. `~/Notes/dev-notes` (default)

## Directory layout

```
$DEV_NOTES_ROOT/
└── <project>/
    ├── reviews/
    │   └── <timestamp>/
    │       ├── code-review.md
    │       ├── security-review.md
    │       ├── architecture-review.md
    │       └── devops-review.md
    ├── plans/
    │   ├── <timestamp>-plan.md
    │   └── <timestamp>-plan.json
    ├── ci-reports/
    │   └── <timestamp>-ci-status.md
    └── metrics/
        └── metrics.jsonl
```

- `<project>` — any slug you pass via `--project` (e.g. `fresnel-beacon`).
- `<timestamp>` — `YYYYMMDD_HHMMSS` (e.g. `20260713_063104`).
- Review role filenames follow `<role>-review.md` where role ∈
  `code`, `security`, `architecture`, `devops`.

`review-aggregator` auto-discovers the **most recent** `reviews/<timestamp>/`
directory (by lexical sort of directory names), so you do not pass the
timestamp explicitly — just keep the `<project>/reviews/<timestamp>/` shape.

## Review report format

A report is a markdown file. Findings are parsed from `### [SEVERITY] Title`
headers and run until the next heading. Three shapes are accepted (all
case-insensitive):

```markdown
### [CRITICAL] SQL injection in db.rs
File: `src/db.rs`
Description: User input is concatenated into a query string without
parameterization.
```

```markdown
| IMPORTANT | Missing auth check |
```

```markdown
- [MINOR] Typo in help text
```

### Structured fields

| Field | Source | Notes |
|-------|--------|-------|
| severity | header / table / bullet | `CRITICAL`, `IMPORTANT`, or `MINOR` |
| title | header / table / bullet | text after the severity tag |
| file | `File:` line (regex `File:\s*`?([^`\n]+)`?`) | optional |
| line | `Line:` line (regex `Line:\s*(\d+)`) | optional |
| description | body text | parser-metadata lines are stripped (see below) |

### Metadata stripping

The aggregator removes these lead-in lines from each finding's **description**
so they are not duplicated in the generated plan:

- `File: ...`
- `Description: ...`
- `Line: ...`
- `Source: ...`

Write them in the report (they are convenient for humans) — the aggregator
will pull `File:`/`Line:` into structured fields and drop the raw lines from the
body.

## Plan format

`review-aggregator` writes a markdown plan containing:

- A header with the generated timestamp and finding counts.
- `## Summary by Reviewer` — counts per role and severity.
- `## 🔴 Do Now (Quick Wins)` — each finding as `### Fix N: <title>` with
  `**Source:**`, `**Severity:**`, `**File:**`, `**Description:**`, and
  `**Action:**`.
- `## 🟡 Defer to Next Phase` — same shape for deferred findings. Carried
  items use `### Carried N:` headings plus a `**Carried over:** from <ts>,
  attempt N` marker. Items are deduplicated by normalized
  severity+title+file: a carried item and a freshly re-reported copy of the
  same finding collapse to one entry (earliest provenance, highest attempt),
  so repeated cycles never accumulate duplicate entries.

The plan's `## 🔴 Do Now (Quick Wins)` section is what the execute
phase consumes.

### From plan to implementation

Simple fixes (≤2 files, ≤20 lines) can be applied directly from the
`Do Now` section. For complex fixes, use the `plan` skill to decompose
each `Do Now` item into bite-sized implementation tasks (see
`references/plan-autodev-integration.md`). The conversion pattern is:

1. Each `### Fix N: <title>` under `🔴 Do Now` becomes a high-level
   plan entry.
2. If the fix involves multiple files, API changes, or new
   dependencies, write it out as a full implementation plan using the
   `plan` skill format (header + bite-sized TDD tasks).
3. If the fix is a single change in one file, execute it directly per
   the autodev execute phase guidelines.

Example conversion:

**Aggregator output:**
```markdown
### Fix 1: SQL injection in db.rs query builder
**Severity:** CRITICAL
**File:** `src/db.rs`
**Line:** 42
```

**Resulting plan-skill prompt:**
"Write an implementation plan for: Fix SQL injection in db.rs query
builder (CRITICAL). File `src/db.rs:42`. Replace string concatenation
with parameterized queries. Use the plan skill format with bite-sized
TDD tasks."

### Plan file naming convention

Aggregator-generated plans use the timestamp format from their source
review directories: `<timestamp>-plan.md` (e.g.
`20260714_080000-plan.md`). Manually authored implementation plans that
extend an aggregator plan should use the same timestamp to preserve
traceability back to the reviews that produced them.

### Plan JSON sidecar

Alongside every generated `<timestamp>-plan.md`, review-aggregator writes a
machine-readable mirror `<timestamp>-plan.json`:

```json
{
  "generated": "2026-08-25T12:00:00",
  "items": [
    {
      "role": "code",
      "severity": "CRITICAL",
      "title": "SQL injection in query builder",
      "description": "...",
      "file": "src/db.rs",
      "line": 42,
      "carried_from": null,
      "attempt": 0
    }
  ]
}
```

Consumers (execute, carry-over, external tooling) should prefer the sidecar;
the markdown plan remains the human-readable artifact. `carried_from` is the
origin-plan timestamp for items carried over from a previous plan, and
`attempt` counts how many generations an item has been carried.

## CI report format

`ci-check` writes a markdown report under `ci-reports/<timestamp>-ci-status.md`
summarizing local test results and GitHub Actions CI status for the project.

## Metrics file

`run-pipeline` — and only `run-pipeline` — appends one JSON line per
**successful** run to `<root>/<project>/metrics/metrics.jsonl`. The file is
append-only: one run of any phase (`review`, `plan`, `execute`, `full`,
`verify`, `release`) adds exactly one line, and a failed run adds nothing.

```json
{
  "timestamp": "20260101_000000",
  "recorded_at": "2026-11-30T02:26:00Z",
  "project": "fresnel-beacon",
  "phase": "full",
  "phase_timings_ms": { "aggregate": 10, "execute": 0, "review": 0 },
  "confirmed_fixes": 3,
  "regressions": 1,
  "cost_usd": 0.42,
  "net_fixes": 2,
  "net_fixes_per_minute": 12000.0,
  "verification": "pending"
}
```

| Field | Type | Source | Notes |
|-------|------|--------|-------|
| `timestamp` | string | run | `YYYYMMDD_HHMMSS` of the run — the same key as its `reviews/<timestamp>/` dir and `<timestamp>-plan.md`. |
| `recorded_at` | string | clock | When the line was written, RFC 3339 UTC. |
| `project` | string | `--project` / repo name | Same validated name as the directory. |
| `phase` | string | CLI | The phase that ran. |
| `phase_timings_ms` | object | measured | Wall-clock milliseconds per executed phase (`review`, `aggregate`, `execute`, `verify`, `release`). Only phases that actually ran are present; keys are sorted. |
| `confirmed_fixes` | integer or `null` | `--confirmed-fixes <N>` | `null` when omitted. |
| `regressions` | integer or `null` | `--regressions <N>` | `null` when omitted. |
| `cost_usd` | number or `null` | `--cost-usd <FLOAT>` | `null` when omitted. |
| `net_fixes` | integer or `null` | derived | `confirmed_fixes − regressions`; `null` when either input is missing. |
| `net_fixes_per_minute` | number or `null` | derived | `net_fixes` per minute of *measured* phase time; `null` when `net_fixes` is unknown or the measured time is 0 ms. |
| `verification` | string or absent | derived | `"pending"` only on the row written by a `full` run that stopped after execute instructions. Omitted for single-phase runs and for the resumed `verify`, so a paused cycle is not mistaken for a finished one. |

A cycle that pauses in `full` and is later finished with `verify` produces two
rows sharing the same `timestamp`: the first carries `phase: "full"` and
`verification: "pending"`, the second `phase: "verify"` with no `verification`
field. Consumers must group by `timestamp` and use both fields to reconstruct
one logical cycle.

**Observational only.** There are no thresholds: nothing in AutoDev reads this
file back, gates on it, warns about it, or makes automatic decisions from it.
A run never fails because a metric could not be recorded (that is only logged
as a warning). Missing inputs stay `null` — numbers are never invented.

Timing caveat: `phase_timings_ms` covers what `run-pipeline` itself executes.
In agent-orchestrated mode the review and execute phases only *print*
instructions — the reviewing and fixing happen in your agent, outside the
process — so those entries are near zero, and `net_fixes_per_minute` is a
per-minute-of-binary-time figure, not per minute of cycle effort. Compare
lines with each other, across many cycles; do not read a single
`net_fixes_per_minute` as an absolute productivity measure.
