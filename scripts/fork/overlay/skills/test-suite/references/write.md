# Write a test

Read before adding a test or fixing a bug test-first.

## What a change gets

| Change | Coverage |
|---|---|
| Bug fix or new behaviour | Cover the required outcomes and distinct failure cases; extend existing tests first. |
| Refactor, rename, move | Keep checks for the preserved contract; add one only for a meaningful gap. |
| Removal | Retire obsolete tests and keep coverage of the remaining behaviour. |
| Docs, copy, style, config values | Inspect; exercise the behaviour if it changes. |

Only a test owning a lasting contract joins the suite and its CI lane.
Reproductions, probes and one-off checks are scratch: they live in a temp
directory outside the repository, are never committed, and are deleted when
the task ends. A scratch reproduction that proves a bug becomes the
regression test above or is deleted, never both kept.

## Steps

1. Name the behaviour and its owner: the one contract this test owns, beside
   the code it exercises. If a test already owns it, extend that test
   (`references/suite-design.md`). Result: one file and test name chosen.
2. Name the production change that would make the test fail; if you cannot,
   redesign it around an observable behaviour. Write the test through the
   user's interface (caller, CLI, HTTP, rendered output) with the expected
   value from the requirement, not from running the code. Assert the rendered
   output, not the inputs: render tests passed while the real screen hid a
   row. Show a new regression test failing first when feasible and useful.
   Otherwise explain the evidence for the defect. An existing failing test already counts as that
   evidence.
3. Apply `references/reliability.md` for any time, process, port, file,
   environment, locale or platform dependency. Result: no fixed sleep, no
   fixed port, no unrestored global, no host-locale assumption.
4. Make it pass with the smallest change, then rerun the same file. Add a case only for a distinct
   uncovered risk.
5. Put it in the lane its duration and needs call for (`suite-design.md`).

## Done when

The focused check proves its named behaviour. Report the before/after results
for a regression, and complete the checks required for the affected scope.
