# Verification

- Check the requested outcome through its real entry point. Inspect
  nonbehavioral edits. Start narrow, covering affected contracts and project
  requirements. Respect user test preferences. Run supplied commands
  unchanged except inputs.
- Derive expectations independently. Keep the mechanism under test intact.
  Demonstrate bugs before fixing when useful and feasible, then verify.
  Reuse passes only while code, checks, inputs, dependencies and environment
  remain relevant and equivalent. Honor final-run requirements.
- Run performance checks alone and heavy runs sequentially. Stop temporary
  processes you started once unneeded. Keep requested services and apps
  running for their intended lifetime and verify availability.
- Fix failures in scope or caused by your change. Establish unrelated causes
  by comparable baseline or causal trace. Preserve valid assertions.
  Never mask failures with skips, sleeps or timeouts.
- Retry a confirmed transient failure once when safe. Otherwise diagnose
  and change the relevant condition first. After two failed fixes, test their shared assumption. Without new evidence, stop that approach, try viable
  alternatives and finish independent work.
- Report verified results and material missing, skipped, blocked or failed
  checks. Review alone cannot prove completion. Honor merge and release gates.
