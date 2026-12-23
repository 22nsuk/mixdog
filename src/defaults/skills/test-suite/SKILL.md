---
name: test-suite
description: Write, run, diagnose, prune and audit a project's tests without overloading the machine.
when_to_use: 'Write, fix, run, diagnose, prune or audit tests, flaky failures, suite health; not live UI checks.'
dependencies:
  tools:
    - type: tool
      value: read
    - type: tool
      value: shell
---

# Test suite

Owns how tests in any project are written, run during a change, diagnosed when
they fail intermittently, pruned and audited. The project's own
commands, lanes and conventions win over every default here; this skill
supplies the judgement and procedure around them. Driving a running app or
device by hand is outside it.

## Pick the mode

Read the mode's procedure before acting.

- **Write** — Add a test, fix a bug test-first: `references/write.md`; adding a new test area also `references/case-management.md`
- **Run** — Check a change while editing: below
- **Diagnose** — A test fails sometimes, only in a full run, only in CI, only on this machine: `references/diagnose.md`
- **Prune** — Duplicate, dead, obsolete or worthless tests; any change that edits an existing test file: `references/prune.md`
- **Audit** — Review the suite's health or a whole area: `references/case-management.md`

## Prerequisites: find the project's own way

Before the first run, look for the project's focused test command in this
order, and stop at the first source that gives it plus any constraint that
affects the change (lane, setup, needed service): `AGENTS.md` or `CLAUDE.md`,
`docs/testing*`, `CONTRIBUTING*`, package scripts (`package.json`, `Makefile`,
`pyproject.toml`, `Cargo.toml`), then CI workflows. Do not survey every
manifest or CI lane. If the project documents a focused command, use it.
Otherwise use the runner's own selection: `node --test <file>`, `vitest run <file>`,
`jest <file>`, `pytest <file>::<test>`, `go test -run <Name> ./<pkg>`,
`cargo test <name>`.

## Machine rules

Tests run on the user's working machine. These hold in every mode.

- Follow shared Verification for resource limits, evidence reuse and retries.
  Run heavy checks in sequence. A rerun needs a relevant change unless
  the failure is confirmed transient and one retry is safe.
- Never loop a test to "reproduce" flakiness here, and never shard in
  parallel locally; repetition belongs to CI history.
- Never skip or disable a failing test: fix it, or report it and leave the
  decision to the user. Only a capability skip (a platform or tool the test
  needs is absent) is allowed, and its reason names that capability.
- Stop temporary test processes you started, including detached servers and
  load generators. Confirm they exited by PID or command line. If the user
  asked to leave an app or service running, keep it up for the requested
  duration and verify availability.

## Run

1. Run the smallest covering set and check which cases actually ran.
2. Before an expensive run depends on a new or changed evaluator, try one
   known failure. Check that it fails for the intended reason. If it passes,
   fix the fixture or evaluator before trusting the larger run.
3. Finish with checks required by the project and affected contracts. Reuse
   results under the shared Verification rules.

## Resources

- `references/reliability.md` — read when a test touches time, processes,
  ports, files, environment, locale or the platform, or when diagnosing.
- `references/flaky-policy.md` — read when a failure is intermittent.
- `references/suite-design.md` — read when writing a test, choosing its lane
  or file, or reviewing how a suite is organized.
- `scripts/inventory.mjs` — run for Audit; read-only, bounded, Markdown or
  `--json`.
