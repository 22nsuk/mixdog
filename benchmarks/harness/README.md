# Local harness checks

Run from the repository root with Node 22.23 or newer and the existing test dependencies.

## Sample tool use

```sh
node --import tsx benchmarks/harness/harness-metrics.mjs --limit 10
node --import tsx benchmarks/harness/harness-metrics.mjs --since 2026-12-18T12:20:00+09:00 --position latest
```

The CLI attaches to a running core. Use `--runtime <directory>` for another local runtime.
Run separately on each host. Among the first 100 listed threads, select up to `--limit`
(1–100, default 10) idle threads. Filter **creation time** with inclusive `--since` and exclusive
`--before`. Date-only values use local midnight. Use timestamps with an explicit offset for
deployment comparisons. The cutoff selects threads. It cannot verify the build used for each call.

The desktop Quality tab uses the current connection, a 10-thread limit and an optional local
start date. Apply filters to load a fresh sample. SSH windows transfer model messages over that
connection. The web client has no reader. The CLI prints aggregate values. The tab keeps the
aggregate in memory while open. Neither writes messages to a new store.

Each thread contributes **one** contiguous page of up to 100 available model messages.
`--position first` is the default. `--position latest` reads the count with limit zero before
fetching the final page. Each request can read the entire context inside the core. A count
change between reads invalidates that sample. Do not add both positions together as they may
overlap. A page can start after compaction or split a tool batch. Message coverage uses the
available context. Session compactions and CLI token totals cover the thread snapshot.

The CLI reports `selected` threads, successful `sessions`, and `unavailable` threads.
Only threads with both a valid page and a context token snapshot contribute to the aggregates.
`tokenCoverage` reports attempted, succeeded, and unavailable snapshots separately; a failed
page never attempts token collection. Use `--strict` to exit nonzero at the first unavailable
thread without printing a report.

- Top-level tool counters and model groups exclude retired standalone `git` and `github`.
  Their counters live under `legacy`. Git commands run with `shell` stay in the main group.
  The lowercase final segment of the recorded model ID determines the group, including
  prefixed Astra IDs. Missing IDs are `unknown`, unlisted IDs are `other`. Matching across
  batches requires the same nonempty original provider and model ID, even within a group.
- Tool errors divide errors by matched normal and error results. Calls include skipped and
  pending calls. Todo share divides todo calls by all calls in the selected group.
- The reread metric counts edits, not distinct paths. `successfulPathEdits` counts each
  successful single-path content edit or overwrite, addressed by `file_path` or, when that
  is missing or empty, by `path`. Successful moves and deletes are counted separately as
  `successfulPathMoves` and `successfulPathDeletes`. Patches are outside this metric.
- A normal read result does not show which targets were read. The tool skips files over its
  per-call limit and answers a missing path normally. `immediateRereads` therefore counts an
  edit once only if a read in the next assistant batch names the same literal path, including
  in multi-path reads, and its result records that literal as delivered: tool metadata with
  code `read_targets` and a `delivered` list of the requested literals. One such read can
  count for multiple edits to that path in the preceding batch. An edit left uncounted that
  a matching read answered normally without that record counts once in `rereadUnknownResult`.
  Both apply only within one user turn, on the same recorded route, and after a batch whose
  results all arrived. Output text is never parsed. The read tool does not write this record
  yet, so every reread is currently reported as unknown.
- A sample can stop before the context does. `rereadUnobserved` counts an edit whose next
  batch lies beyond the sample, or whose matching read has no result in it, even if another
  matching read answered without the record. Such an edit is neither reread nor left alone,
  so take it out of the denominator. Over `successfulPathEdits - rereadUnobserved`, the rate
  is `immediateRereads` at least and at most that plus `rereadUnknownResult`. The Quality tab
  shows this range, and no rate when no edit was observed.
- Compare adjacent assistant batches within one user turn on the same route and recognized
  tool. Reserve identical arguments first (sorted object keys, original array order). One
  remaining failure and one new candidate form a changed pair. Count ambiguous failures
  separately. The rate is `changedPairNormal / changedPairCompleted` (normal or error).
  This includes state checks and other actions. It measures responses, not task completion.
- For changed pairs, count a comparable retry only for the same action and identifiable
  target (such as a literal path, task ID, tab and element, or identical command and cwd).
  `sameTargetNormal` and `sameTargetErrors` report response kinds within that subset.
  Count state checks, different actions, different targets and unknown targets separately.
  Missing or skipped results and normal shell responses without structured facts contribute
  to `followupUnknownResult`. This result dimension overlaps the target categories.
- Shell facts describe the second call in any changed pair. Separate exit zero, nonzero,
  queued and background using only structured tool metadata. An exit code alone does not
  determine success. Output text, including exit markers in old sessions, is never parsed.
- A repeat search matches a successful grep, glob, find or code_graph in the user turn.
  Only read, list, todo and search batches preserve matches.

## Check context notices and browser recovery

```sh
node --import tsx benchmarks/harness/measure-notices.mjs <mixdogd>
node --import tsx --test benchmarks/harness/recovery.test.mjs apps/desktop/src/shared/usage-quality.test.mjs
```

From `native/core`, run `cargo test --locked -p mixdog-ai --features test-support --test it context_notices_count -- --nocapture`
to inspect the Anthropic request bodies offline. The four requests use a fixed history
with two fresh notices, including a synthetic post-compaction notice. The direct Opus 4.8
codec sends 1, 1, 2, 2 copies (two fresh, four historical). Each system reminder clears at
the next user message. Sonnet 4.6 and a custom endpoint send 1, 0, 1, 0. Real compaction can
discard earlier history. These counts describe serialized text only. The CLI reports cache
reads and writes for whole threads. Per-notice cache hits and charges are unknown.

The OpenAI Chat notice fixture uses isolated profiles and a loopback provider reporting 69%, 72% and 86%
of a 200,000-token window. Each case has three user turns with a tool call and follow-up.
Compare the wire count with the assistant's stored `turnReminder` metadata. The estimate for
these ASCII lines uses four characters per token and excludes framing, caching and billing.

The metrics CLI also reports `recovery.context` for recorded notices, counting identical
consecutive measurements separated by a user message and resetting at compaction notices.
`recovery.astraBrowser` tracks Astra browser errors mentioning stale or detached references,
a missing ref or a fresh snapshot. It separates single-browser-call cases from parallel
ones and follows the next browser action within the same turn and recorded route. For same-tool,
same-action attempts, compare normal responses over completed attempts directly and after
one normally returned snapshot. A missing follow-up contributes to neither denominator. These
signals cannot establish the intended target, task completion or the effect of a rule.

## Compare shipped and experimental retry instructions

```sh
node --import tsx benchmarks/harness/measure-prompt.mjs <mixdogd> . --experiment
```

The default E2 run uses the shipped rules. The experiment starts isolated profiles on a scripted
loopback provider. It measures a temporary package without the Astra browser rule (`control`),
the shipped rules (`shipped`), then the same rules with `benchmarks/harness/git.md` added to
the temporary routes (`candidate`). The Git instruction requires `shell` and stays outside the
product. `browserDelta` and `gitDelta` isolate the successive changes. `delta` spans both.
Each comparison holds the executable, model ID, browser flag and Balanced mode constant.
The check asserts which instructions actually reach the provider and
rejects changed tool definitions. System token estimates depend on the binary and package.

The Git hypothesis is that Astra and Sol will locate an existing checkout after a wrong-directory
error. The browser hypothesis is that Astra will resolve a stale target using current page state.
Opus and Mythos are controls. The scripted provider exercises prompt delivery only.

To measure behavioral effects, compare matched runs with a real model at fixed effort, tool access
and task state. Alternate the order and reset the fixture between runs. For Git, start one level
above a checkout and verify the correct repository was read without creating another. For the
browser, replace a target after navigation and verify the intended action occurred exactly once.
Include a valid starting directory and a stable page as controls. Score task completion and side
effects first, then errors, additional calls and token cost.
