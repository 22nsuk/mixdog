---
name: test-suite
description: Write only the tests a change needs, run them, and find out why tests fail.
when_to_use: 'Add, change, review tests, even in a fix; run; failing, flaky; too many, useless if no code-tidy.'
dependencies:
  tools:
    - type: tool
      value: read
    - type: tool
      value: shell
---

# Test suite

Owns which tests a change gets, how they are written, checked before handover,
run during a change, and diagnosed when they fail. The project's own rules for
tests win over every default here, the bar included. Driving a running app or
device by hand is outside.

Clearing or reviewing the tests of a project or a large area belongs to the
skill `code-tidy`. Only when it is not offered, follow
`${MIXDOG_SKILL_DIR}/../code-tidy/references/clear-tests.md`; its inventory
command is
`${MIXDOG_SKILL_NODE} "${MIXDOG_SKILL_DIR}/../code-tidy/scripts/inventory.mjs" <project-root>`.

## Pick the mode

Read the mode's procedure before acting.

- **Write** — Add or change a test, also inside a fix or feature: `references/write.md`
- **Check** — Before handing over or reviewing a change with tests: "Before handing over" in `references/write.md`; a review only reports
- **Run** — Check a change while editing: below
- **Diagnose** — A test fails, sometimes or always, only in a full run, only in CI, only on this machine: `references/diagnose.md`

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

1. Reuse valid passes under the shared Verification rules, including those
   from agents. Run the narrowest remaining checks and confirm which cases ran.
2. Before relying on a new or changed evaluator for a costly run, confirm
   it catches a known failure for the intended reason.
3. For a shared contract or integration point, Lead or the assigned tester
   runs the broader checks once after all pieces are in. Otherwise stop at
   the covering file unless the project requires more.

## Resources

- `references/reliability.md` — read when a test touches time, processes,
  ports, files, environment, locale or the platform, or when diagnosing.
- `references/flaky-policy.md` — read when a failure is intermittent.
- `references/suite-design.md` — read when writing a test, or choosing its
  lane or file.
