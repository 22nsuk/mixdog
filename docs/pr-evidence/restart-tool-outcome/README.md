# Crash recovery validation

Evidence for [tribgames/mixdog#483](https://github.com/tribgames/mixdog/issues/483).

- Baseline: v1.5.3 / `382057333e23bb93bc6747289e452ec3cc04cbca`.
- Proposed code: `85941570b437fe555cf537aeaac44ab43fa1b553`.
- Tested source tree: `6410ac695a08836ccb288b2178435b592f981ce7`. The published commit and the local validation commit have this identical tree.
- Platform: isolated Linux x64. Windows and macOS were not exercised.

## Actual process crash

The final `restartRecoveryCheck()` in `scripts/rust-core/smoke-mixdogd.mjs` starts the production core, store and shell. A local scripted provider asks the shell to run a fixture that appends `once\n`, calls `fsync`, signals that the write happened, and stays alive without returning. The check confirms that no tool result is saved, kills the owned core process tree without a stop RPC, and reopens the same profile.

| Observation | Baseline | Patched core |
| --- | --- | --- |
| File contents after the write, reopen and UI inspection | Exactly `once\n` | Exactly `once\n` |
| Recovered tool result | `Cancelled` | `[status: cancel-unconfirmed]` and the missing-result explanation |
| New regression's outcome | Expected assertion failure on the result | Passed |
| Recovered client snapshot | Not reached by the new assertion | One matching unknown result and one interrupted turn |
| Automatic provider/tool replay on reopen | Not reached by the new assertion | None |
| Explicit continuation request | Not reached by the new assertion | Same unknown result and state-check / conditional-retry guidance sent to the provider |

Both final runs use the same scenario source and process helper. The UI profiles were created as interactive sessions through the normal `thread/start` API, so they appear in the normal desktop session list. No stored records were edited to make them visible. The after profile contains the explicit follow-up turn used to inspect the next model request.

The regression is included in the regular smoke command:

```sh
node scripts/rust-core/smoke-mixdogd.mjs --mixdogd /path/to/mixdogd
```

It is also exported as `restartRecoveryCheck(bin, root)` so an isolated profile can be retained for desktop inspection.

This verifies recovery's behavior and the instructions sent to the model. It does not establish exactly-once behavior for arbitrary external actions or guarantee that a real model always follows those instructions.

## Actual desktop UI

The normal built Electron main, preload and renderer opened each real recovered store with its corresponding core binary. The driver selected the session through the normal UI and inspected English and Korean in both the default collapsed and expanded states. It did not inject a session snapshot, tool result or new prompt.

Both app runs exited normally with no observed renderer exceptions. The side-effect file remained unchanged. Captures are the original 1440 × 1000 PNGs at device scale 1; no compositing, cropping or device emulation was used.

| State | Before | After |
| --- | --- | --- |
| English, collapsed | [Run 1 command stopped](before-en-collapsed.png) | [Run 1 command: Outcome unknown](after-en-collapsed.png) |
| English, expanded | [Stopped](before-en-expanded.png) | [Outcome unknown](after-en-expanded.png) |
| Korean, collapsed | [커맨드 1회 실행 중지됨](before-ko-collapsed.png) | [커맨드 1회 실행: 결과 확인 불가](after-ko-collapsed.png) |
| Korean, expanded | [중지됨](before-ko-expanded.png) | [결과 확인 불가](after-ko-expanded.png) |

The expanded row preserves the raw tool explanation: “No result was saved before the restart. Changes may already have taken effect.” The status envelope is hidden. Existing translations supply the UI labels; the raw tool output remains English.

The additional renderer regression passes actual `rowOf()` projections for shell, read, write, edit and task calls through classification, group summary and expanded presentation. Before the final renderer correction, five non-shell cases incorrectly returned `done`; afterward all 96 tests in the two affected test files passed. Existing task cancellation and reported job statuses retain their original outcomes.

## Environment adaptations and scope

This execution environment does not expose `/proc/self/task/<tid>/children` and denies Unix-domain sockets. The following adaptations were confined to the validation launcher, with identical versions used before and after:

- The scratch copy of `treerun` enumerated its own children through `/proc/<pid>/status` and `PPid`. The original pidfd kill/reap path and final `waitid(P_ALL) == ECHILD` completion condition stayed intact. Four helper ownership tests passed, including preservation of an unrelated process. [Exact adaptation](linux-helper-adaptation.diff).
- An external `flock` held the isolated desktop profile exclusively. A preload replaced only `app.requestSingleInstanceLock` after checking that lock. [Exact adapter](single-instance-adapter.cjs).
- An owned Xorg dummy display, authenticated with a fresh Xauthority cookie, provided GTK and native window services. The app's ordinary window-state setting provided the viewport size. No product file or renderer bundle was patched for capture.

These observations therefore cover the actual Linux application and recovery path under an adapted test launcher. They are not a stock packaged-launcher or physical Windows/macOS check. None of these environment adaptations is included in the code PR.

[evidence.json](evidence.json) records the core, source, bundle, adapter and screenshot hashes, captured labels, process exits and file-content checks. It omits credentials and private profile data. The full required npm commands and focused Rust results are recorded in the PR description.
