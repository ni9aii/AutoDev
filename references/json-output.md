# `run-pipeline --json` Output Contract

When invoked with `--json`, `run-pipeline` emits a single JSON object on
**stdout** after the pipeline completes. All human log output (including Hermes
review instructions) is routed to **stderr**, so stdout stays clean for piping
and parsing.

## Example

```bash
run-pipeline /path/to/project review --json 2>/dev/null
```

```json
{
 "status": "success",
 "version": "0.4.0",
 "project": "/path/to/project",
 "phase": "review",
 "mode": "hermes",
 "timestamp": "20260713_063104",
 "output_dir": "/home/you/Notes/dev-notes/AutoDev/reviews/20260713_063104"
}
```

## Fields

| Field | Type | Description |
|-------|------|-------------|
| `status` | string | `"success"` when the pipeline completed without error. |
| `version` | string | AutoDev package version (`CARGO_PKG_VERSION`). |
| `project` | string | Absolute or relative path to the target project. |
| `phase` | string | One of `review`, `plan`, `execute`, `full`, `verify`, `release`. |
| `mode` | string | Always `"hermes"` (agent-orchestrated; kept for backward compatibility). |
| `timestamp` | string | `YYYYMMDD_HHMMSS` of this run; also used in artifact paths. |
| `output_dir` | string | Directory where this run's artifacts are written. |
| `verification` | string, optional | `"pending"` only for `phase: "full"`, which stops after execute instructions and does not verify. Omitted for every other phase. |

## Notes for integrators

- **Parse stdout, ignore stderr.** Log lines carry an `[auto-dev]` prefix and
 go to stderr; only the JSON object is on stdout.
- On a fatal error the process exits non-zero and prints an error to stderr;
 no JSON is emitted. Check the exit code before parsing stdout.
- The `output_dir` is where the run wrote (or would write) its reviews/plans;
 use it to locate generated artifacts after a successful run.
- `status: "success"` on `full` means review → aggregate → execute finished,
 **not** that verification passed. Check for the additive
 `verification: "pending"` marker, then resume with `verify` after applying
 the fixes.
- `verify` is a real phase: `phase: "verify"` with `status: "success"` means
 the local test suite and the CI check both passed, and the summary carries
 no `verification` marker.

## Metrics are not in the summary

The observational cost-efficiency flags (`--confirmed-fixes`,
`--regressions`, `--cost-usd`) do **not** change the summary object: nothing
is echoed to stdout and the shape above stays exactly as it is. Instead,
every successful run of any phase appends one JSON line to
`<dev_notes_root>/<project>/metrics/metrics.jsonl` (see
[dev-notes-schema.md](dev-notes-schema.md#metrics-file) for the record). A
`--json` consumer that wants the metrics reads that file; the run result is
unaffected if the metric could not be recorded.

Metrics are OBSERVATIONAL: no thresholds, no gating, and no automatic
decisions are derived from them.
