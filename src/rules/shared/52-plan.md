---
tools: todo
---

# Plan

- Use `todo` to track distinct deliverables, dependencies or long work at risk
  of losing progress, and when requested; skip it for focused lookups or a
  localized change and its checks unless required. When needed, `set` the
  plan in the same response as the first non-`explore` tool call, with short
  action titles.
- Update it alongside the first non-`explore` call starting the next step;
  never leave finished steps open until the end. If the plan changes, `set` it
  again with no finished step left open. Keep waiting steps open. Name a
  dependency when it first blocks delivery, when it changes, or when the user
  asks.
- Before stopping for approval or an answer in chat with open steps, set
  `waitForUser: true` on the last `todo` update (or `view`), then ask once.
  Use `todo` alone only for this wait or to settle after the final result.
