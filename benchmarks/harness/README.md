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

The CLI prints aggregate values and writes no messages to a new store. The app has no view of
them.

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
- `rates` gives the shares to compare by, for all sampled calls, by model and under `legacy`:
  `errors` (and `errors.<tool>`), `unchangedRetriesPerError`, `normalAfterArgumentChange`,
  `repeatedSearches` and `todoShare`. One without a denominator is left out.
- Tool errors divide errors by matched normal and error results. Calls include skipped and
  pending calls. Todo share divides todo calls by all calls in the selected group.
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
- Shell facts describe the second call in any changed pair. A command sent to the background is
  known by the result's metadata, one that exited by the exit code its result opens with. Exit
  codes further down are the command's own output and are never read. That metadata does not tell a
  running command from one still waiting for a slot: `shellBackgroundOrQueued` counts both.
  `shellBackground` and `shellQueued` come only from builds that recorded them separately.
  An exit code alone does not determine success.
- A repeat search matches a successful grep, glob, find or code_graph in the user turn.
  Only read, list, todo and search batches preserve matches.

## Check the sample and recovery metrics

```sh
node --import tsx --test benchmarks/harness/*.test.mjs
```

The metrics CLI also reports `recovery.context` for recorded notices, counting identical
consecutive measurements separated by a user message and resetting at compaction notices.
`recovery.astraBrowser` tracks Astra browser errors mentioning stale or detached references,
a missing ref or a fresh snapshot. It separates single-browser-call cases from parallel
ones and follows the next browser action within the same turn and recorded route. For same-tool,
same-action attempts, compare normal responses over completed attempts directly and after
one normally returned snapshot. A missing follow-up contributes to neither denominator. These
signals cannot establish the intended target, task completion or the effect of a rule.
