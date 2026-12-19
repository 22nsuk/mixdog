# Local harness checks

Run from the repository root with Node 22.23 or newer and the existing test dependencies.

## Sample tool use

```sh
node --import tsx benchmarks/harness/harness-metrics.mjs --limit 10
```

The CLI attaches to the running core. Use `--runtime <directory>` for another local runtime or
`--since <ISO date>` to select threads created since a date. It samples up to 100 idle threads from
the first 100 listed. Run separately on each host. The usage dialog's Quality tab uses the same
counters on the current desktop connection with a ten-thread limit. Opening the tab in an SSH
window reads model messages over that connection. The web client has no reader.

Each sample covers the first 100 available model messages per thread. The sample can start after
compaction or end mid-batch. Session compactions and CLI token estimates cover the thread snapshot.
Model groups use the recorded call's model ID. Missing IDs and models outside the allowlist stay in
Other. There is no inference from the thread's current model. The CLI prints counts and estimates.
The tab keeps the aggregate in memory while open. Neither writes messages to a new store.

- Tool errors divide error results by matched normal and error results. Calls also include skipped
  and pending calls. Todo share divides todo calls by all calls.
- An immediate reread is the next tool call reading the same literal path after a successful
  single-path edit. A patch or an intervening result breaks that link.
- A retry is the next call to the same recognized tool in the same model group after an error.
  Compare sorted JSON object keys and preserve array order. Changed-argument success counts only
  retries with normal or error results. Adjacent calls can have different goals.
- A repeat search matches a previous successful grep, glob, find or code_graph call in the user turn.
  Only reads, listings, todo and searches preserve the match. These are signals for inspection.
  They cannot establish a defect or task completion.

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
