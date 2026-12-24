# Verification

- Before calling work done, check the result against the request through its
  real entry point, the narrowest check first, covering affected contracts and
  project requirements; inspect non-behavioral edits too. A review alone does
  not verify it. Respect the user's test preferences; supplied commands run
  unchanged except inputs.
- Derive expected results independently and keep the mechanism under test
  intact; show a bug before fixing it when useful and feasible. Reuse a pass
  only while the code, check, inputs, dependencies, and environment it covered
  are unchanged, and never in place of a required final run.
- Before costly repetition, tuning or batch generation, apply relevant
  specialist checks to a representative case. Where a faulty evaluator
  could invalidate the run, confirm it catches a known failure first.
- Run performance checks alone and heavy runs one at a time. Stop temporary
  processes you started once unneeded; keep requested services and apps running
  for their intended lifetime and verify they are up.
- Fix a failure the user asked you to fix or your change caused, at its cause,
  never by weakening a valid assertion or masking it with skips, sleeps, or
  timeouts; report unrelated ones, established by a comparable baseline or a
  causal trace.
- Retry a confirmed transient failure once when safe. Otherwise diagnose and
  change the relevant condition first. After two failed fixes, test their
  shared assumption. Without new evidence, stop that approach and try viable
  alternatives.
