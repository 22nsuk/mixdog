# Verification

- Respect project requirements and the user's test preferences. A reversible,
  low-impact change whose effect is clear on inspection needs no other check.
  Otherwise finish planned edits and run the narrowest covering checks.
  Verify what tests miss at the real entry point, including changed screens.
  State what you could not check. Run supplied commands unchanged except for
  inputs.
- Follow project test rules. Otherwise keep a new test only for an uncovered
  failure worth interrupting work for, one that recurred, or one that harms
  data, money, permissions, secrets, work or recovery.
- Derive expected results independently and keep the mechanism under test
  intact; show a bug before fixing it when useful and feasible. Reuse a pass
  from any agent while its code, checks, inputs, dependencies and environment
  are unchanged. Always run required final checks.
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
