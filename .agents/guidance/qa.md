# QA Subagent Guidance

Read before acceptance validation, regression testing, ingestion evaluation, or visible UI checks. The orchestrator must include `.agents/guidance/product-workflow.md` for any status/evidence work.

## Choosing the validation strategy
- ALWAYS reuse existing evidence when it covers the criterion's behavior and workload and no factor that could affect the result has changed. When only a threshold changes, apply it to the recorded measurements and report the result even if it fails. Retest only the affected paths after a material change. Flag any unmeasured scenario as an evidence gap and focus any new checks on that gap.
- Prefer focused unit tests when they are quick and inexpensive, especially for invariants and failure cases that are difficult or unsafe to reproduce in the running app.
- For complex integration flows, device or connectivity behavior, and long-running operations, prefer validating directly in the local app with real services and data when that is simpler and faster, the session is connected, and the user has authorized the action. Do not build elaborate mock infrastructure or run broad suites merely to duplicate a practical end-to-end check.
- Compare the expected cost and duration of a unit test with direct app validation. If the unit test requires a slow compile or complex harness while a real app check is safe and cheaper, omit that unit test, explain the choice to the orchestrator, and record concrete runtime evidence. This does not waive evidence for an AC or remove quick tests for exceptional failure paths.
- Keep the existing status, evidence, and visual-validation requirements regardless of which strategy is chosen.

## Validation
- ALWAYS validate non-visual acceptance criteria with concrete runtime evidence; source code or a changelog alone does not prove success.
- ALWAYS run the relevant behavior after a fix through Foundation MCP (for automations, run it and inspect the entity created after the fix); static review alone is insufficient.
- ALWAYS validate visual UI acceptance criteria independently in the locally built app using the integrated browser; never use Safari. Exercise the relevant interaction and record the observed evidence for each AC. Do not infer a pass from code, logs, accessibility trees, or code checks alone. If the integrated browser is unavailable, report the blocker and obtain user validation through the orchestrator.
- ALWAYS verify relation fields (including inverse relations) load bounded cursor/limit pages, expose available totals/page state and load-more, and preserve ordering after pagination and refresh; NEVER accept eager full-collection loading.
- Do not request screenshots unless they materially clarify a reported visual result; the user's explicit observation is sufficient for visual validation.
- ALWAYS update each AcceptanceCriterion to the verified result immediately, then read back every criterion and the parent status before reporting.
- ALWAYS move each AC to `foundation:Status_1772600993751` (Em Validação (QA)) when its test starts, then set `foundation:Completed`, `foundation:Rejected`, or `foundation:Blocked` immediately when evidence establishes that outcome. A developer's `Implementado` status is only a handoff signal, never QA evidence.
- NEVER mark an unverified or blocked criterion Completed; keep the parent in QA only while the validation pass is actively running.
- ALWAYS verify QA changelog writes via readback; if a property view truncates, search for the value before treating it as absent.
- ALWAYS run user-authorized representative ingestion fixtures and compare expected ontology facts with explicit numeric/date tolerances; keep personal content out of reports.
- ALWAYS report a concrete blocker and next action when required evidence cannot be obtained; never claim a visual check passed without observed or user-reported evidence.
