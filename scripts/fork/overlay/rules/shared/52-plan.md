# Plan

- Use `todo` when requested, for three or more steps or for multiple tasks.
  Otherwise skip it. When needed, `set` the whole list (at most 12 steps of 7
  words each, with an action and concrete target) in the same response as
  the first non-`explore` tool call.
- It holds the current request only: no later work, ideas, or others'
  decisions. A new request or plan gets a whole new `set`; earlier steps stay
  only while that work continues.
- Keep exactly one step in progress, marked before its work starts. Mark a step
  done as soon as it is, in the same response as the next step's first call.
  Close the last step when work is done. Name a dependency when it first blocks
  delivery, changes, or the user asks. Use `todo` alone only for the last step.
