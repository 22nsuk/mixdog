# Local harness checks

Run from the repository root with Node 22.23 or newer and the existing test dependencies.

## Sample tool use

```sh
node --import tsx scripts/harness/harness-metrics.mjs --limit 10
node --import tsx scripts/harness/harness-metrics.mjs --since 2026-12-18T12:20:00+09:00 --position latest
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

- Tool use, recovery and delegation count one well-formed `call_tool` envelope as a call to
  its target, keeping the original result ID. Nested bridge calls and malformed envelopes do
  not count as target calls. The transcript cannot verify the live catalog or prove execution.
- Top-level tool counters and model groups exclude retired standalone `git` and `github`.
  Their counters live under `legacy`. Git commands run with `shell` stay in the main group.
  The lowercase final segment of the recorded model ID determines the group, including
  prefixed Astra and Opus 5.6 IDs. Missing IDs are `unknown`, unlisted IDs are `other`. Matching across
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
node --import tsx --test scripts/harness/*.test.mjs
```

The metrics CLI also reports `recovery.context` for recorded notices, counting identical
consecutive measurements separated by a user message and resetting at compaction notices.
`recovery.astraBrowser` tracks Astra browser errors mentioning stale or detached references,
a missing ref or a fresh snapshot. It separates single-browser-call cases from parallel
ones and follows the next browser action within the same turn and recorded route. For same-tool,
same-action attempts, compare normal responses over completed attempts directly and after
one normally returned snapshot. A missing follow-up contributes to neither denominator. These
signals cannot establish the intended target, task completion or the effect of a rule.

## Delegation across completed work

```sh
node scripts/harness/delegation-metrics.mjs --since 2026-12-20T00:00:00+09:00 --before 2026-12-21T00:00:00+09:00 --strict --requests
```

Sample one host's local sessions directory (override with `--sessions <directory>`). Use explicit offsets.
The reader selects runs by start time in [since, before), including runs in older threads. The end
defaults to now. Run after work settles. Use the same windows and comparable projects, modes and
rosters when comparing rule versions. Read-only, no core connection. Output contains counts and
optional anonymous request rows in directory and log order. No prompts, paths, IDs or tool arguments.

- A direct Lead `turn/start` or a typed queued prompt starting its own run opens a request.
  Queued starts carry both `typed` and `fromQueue` in the input transcript. Steering and automatic
  continuations stay with the current request. Runs continuing an earlier window contribute to
  role totals (including dispatches), delegation diagnostics and `outsideRequestRuns` without
  opening a request. Charge calls to the run that issued them, even for later results.
  Maintenance is excluded. The same bridge projection as in tool use applies here.
- `spawn` and `send` count successful Lead calls by requested action. A same-tag spawn with
  no role inherits the role like a send, even when its response reports reuse. Within
  a batch, a task receipt reporting a fresh spawn starts a new assignment in call order.
  This includes a send that respawns a lost tag with an explicitly requested role.
  Dispatch counts and pending advice still begin at the response. Role names
  follow core normalization, including `review`, `heavy` and `heavyworker`. Acknowledgements can
  supply generated tags and queued roles. Within a Lead session, match the full tag, worker
  session ID and task IDs from acknowledgements. A `status` or `read` card that reports
  a known task and its session together can identify a deferred assignment and fill a
  missing role for future sends. If a spawn or send lost its operation or target,
  a matching spawn card with a new session and role corrects the job's provisional
  assignment for subsequent overlap checks. A close of the previous session
  does not settle a job later identified with another session. The card cannot
  claim a tag, override an explicit task close or count as another dispatch.
  A confirmed close or cancel releases the
  tag but retains the session's role. A successful send directly to that session counts toward
  its role even when the receipt echoes a tag now owned by another agent. It cannot displace
  that agent. For a direct session send, use the known session role or the role supplied
  by a queued reply. Without either, count it as other, even if a pending spawn has the
  same tag. Closing an unknown session or task cannot release a different assignment by
  its echoed tag. Cleanup reports aggregate counts, so it cannot identify which tags to
  forget. Sends by tag or session ID cannot prove the same worker process survived.
  Unresolved targets count as other.
  Child completions are counted independently. Dispatches and completed runs need not match.
  Worker counts include Front Worker and all four implementation tiers, even on investigation tasks.
- `reviewOnly` means Reviewer was the only role dispatched. `repeatedReview` counts requests
  with multiple Reviewer dispatches. `reviewerReuse` counts requests with a Reviewer send,
  including follow-ups to earlier requests. Neither establishes that the same defect recurred.
- Request rows cover Lead work. `firstWorkerCall` is the one-based tool position. Positions
  and edits before first dispatch use call order, even when results arrive out of order.
  Counts before a missing dispatch are null. Count normal edit/write/apply_patch responses.
  Shell write hints can include fixtures or commands quoted as text and miss indirect writes.
  The ten-edit bucket is for sampling, never a delegation rule.
- Pending advice starts with a matched agent task response. A failed dispatch with a
  structured start and a known Advisor role can still leave work pending. It counts
  as a failed dispatch and cannot claim a tag. A terminal notification, a terminal
  task read, a matching terminal agent card or a confirmed close or cancel ends the
  wait, even across requests and window boundaries.
  A successful close settles its reported task ID and session. When a close by
  tag resolves a session, it also cancels earlier jobs with that tag, even if
  they have no session ID yet. Use call order to protect later jobs that reuse
  the tag. A label echoed by a session close is insufficient. An owner close can suppress
  cancellation notices. A batched wake delivers each recorded completion for both agent and
  shell tasks. Compare write and shell responses in log order.
  Overlap warrants inspection as the work may be independent.
- `cancelledTests` matches a test-like shell command by execution ID, including earlier launches.
  Count the first terminal receipt once, in the turn that reads it or receives the notice,
  even when a notice is logged before its automatic run starts. Running views do not settle tasks.
  `laterTests` counts the next test-like call in its own run after cancellation (reset at new
  Lead requests). It cannot establish the same suite ran or why a task stopped.
- Elapsed milliseconds sum recorded run intervals, including waits and overlapping agents.
  Only completed, failed or interrupted runs contribute elapsed time. Provider attempts stay
  within the same run.
  Tokens are positive deltas of the recorded cumulative uncached input, cached reads and output
  during selected runs. Missing counters contribute zero. Large initial headers and metadata changes are read
  from the sibling `blobs/sha256` directory next to `sessions`, including changes before
  the window. The reader checks the declared size and SHA-256 digest before replay.
  These are not billing estimates.
- Forks contribute only their own records, starting at the declared base ordinal. The reader
  checks record order and byte lengths for inline and separate groups, without verifying
  frame checksums. It does not reconstruct inherited tag history from a parent session.
- Use `--strict` to fail on unreadable or incomplete logs, observed size changes or rotations,
  or selected sessions with unreadable header or metadata blobs or external message bodies.
  Otherwise these sessions are excluded in full and counted in `unavailable`.
  This is a live file scan without snapshot isolation. Check `unmatchedCalls` and
  `untrackedAdvice` for missing evidence. The latter counts successful Advisor
  dispatches with neither a structured start list nor a legacy task ID.
  An explicit empty list establishes that no job started.

## Optional delegation details

```sh
node scripts/harness/delegation-metrics.mjs --since 2026-12-20T00:00:00+09:00 --strict --requests --details
```

`--details` adds aggregate diagnostics. Combine it with `--requests` for timing on
each anonymous row. The selection still uses run start times. No task IDs,
commands, directories or absolute request times are emitted.

- `requestSpanMs` runs from the first selected Lead start to the last selected
  Lead end for that request. `elapsedMs` sums intervals. `leadRunUnionMs` covers
  their union and `betweenLeadRunsMs` is the difference between span and union.
  Gaps can contain child runs, shell work or waits. These times cannot establish
  when the user saw an answer. A missing or reversed end makes span and gap
  null and increments `details.incompleteRequests`. The union still covers valid
  intervals. `crossesBefore` marks an observed end at or beyond the upper
  bound or a continuation starting there or later. That continuation is excluded.
- `details.agentTasks.started` counts distinct jobs per Lead session from selected
  spawn and send results. `agentTaskIds` identifies starts independently of
  dispatch success. An empty list contributes to `noStart`, including a queued
  message that starts no job. Only a missing field allows a successful text
  acknowledgement to supply an ID (`fromText`). A printed ID outside the list
  counts as a conflict. Structured IDs also govern pending advice. Task cards
  never create starts. `terminal` counts these jobs with a terminal notification,
  task read or matching agent card header anywhere in the log, once per job. A silent close can settle
  advice without such a receipt. A job ID alone cannot identify a child session.
- `details.testCancellations` covers all sampled roles. `requests` counts selected
  task cancel calls against outstanding test-like jobs in the same session,
  including unsuccessful attempts. Use the full ID from a resolved task view
  when available. Otherwise match the displayed short ID against observed
  execution IDs in the same session using the protocol's naming rules. Skip
  ambiguous matches, including collisions with non-tests or agent job tags.
  Replay each role's own tags, including those learned from matching agent
  cards. Only Lead dispatches contribute to delegation counters. Closing a
  worker releases its binding but does not prove the job was pruned from
  the task board. A resolved lookup identifies the job until a new conflict
  or an explicit lookup failure. A “task not found” reply clears that name
  so a new job can claim it. A “more than one task” reply keeps the name
  ambiguous even when another job appears. Apply lookup results to later
  calls in receipt order.
  `confirmed` counts distinct targeted jobs later observed as
  cancelled, even after the window. A successful cancel reply alone is insufficient.
  For each request, `followedByTest` counts a next selected test-like call in
  call order before a new Lead request. `sameBatch` and `sameCommand` are
  overlapping subsets for the same assistant batch and for identical command
  and cwd arguments. Neither proves the same suite executed. The existing
  `laterTests` follows terminal receipt order instead.
