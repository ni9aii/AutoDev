# Reviewer Triage — running reviewers on cheap/free provider models

When reviewers (or any delegate_task subagents) run on cheap/free provider
models instead of the parent's model, apply this procedure. It exists because
a free-model batch produced one excellent report, one partial, one
hallucinated and one empty — in a single run.

## Pinning the model

- Subagent model/provider is set in the harness config's `delegation` section
  (`model`, `provider`, `fallback_providers` chain) — it cannot be passed per
  dispatch. Back up the config before editing; the revert is deleting the
  three keys.
- Keep a fallback chain of 2–3 models; free tiers rate-limit (429) under
  concurrent load.

## Load discipline

- Single reviewer at a time: usable output, ~1–2 min latency.
- 4+ in parallel on a free tier: roughly half the reports come back empty or
  fabricated, latency balloons 5–10x. If you fan out, expect garbage and
  triage everything; or run reviewers sequentially.

## Mandatory triage before executing any plan

1. **Verify the artifact exists at the expected dev-notes path with the right
   `<role>-review.md` name.** Reviewers on weak models frequently write to the
   wrong location, mislabel the role, or emit JSON instead of markdown —
   relocate/normalize before aggregation, and treat a missing report as a
   failed reviewer to re-run, not as "no findings".
2. **Check every CRITICAL against the actual code** (grep the claimed
   symbol/line) before adding it to the plan. Typical fabrication modes:
   - claims a function is missing that exists in another module;
   - claims an invariant is violated while a mechanism elsewhere (decision
     matrix, reconciliation loop) makes it self-healing — check the whole
     cycle, not the one function;
   - flags patterns the project's AGENTS.md explicitly sanctions (these are
     rejections, not fixes — note the reason in the plan).
3. **Cross-check reviewers against each other**: when two reviewers disagree
   on the same fact (one verified no unwraps, another claims many), trust the
   one that shows evidence of having run the checks.
4. **Re-run failed reviewers singly** (no parallel load) with an explicit
   instruction to write a real markdown report to the exact path; an empty
   second report means do the review yourself and record that it was
   parent-authored.

## Plan hygiene

Every rejected finding goes into the plan's rejected section with a reason —
the next review cycle reads it and stops re-raising the same false positive.
