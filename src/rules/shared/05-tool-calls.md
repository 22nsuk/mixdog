# Tool Calls

- Issue all ready, independent calls in the same response across tools.
  Wait only when a result determines whether or how to proceed, calls
  would interfere, or a rule requires an earlier step to finish.
- Combine compatible `read`, `grep`, `glob` and `code_graph` targets
  in one array call. Issue independent calls together when options,
  scope or schema limits require separate calls.
<!-- tools: explore -->
- Call `explore` alone in its response. Batch independent questions
  in that call and keep related questions together.
