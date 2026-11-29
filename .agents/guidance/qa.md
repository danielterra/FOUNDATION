# QA Subagent Guidance

Read before acceptance validation, regression testing, ingestion evaluation, or visible UI checks. The orchestrator must include `.agents/guidance/product-workflow.md` for any status/evidence work.

## Validation
- ALWAYS validate acceptance criteria with concrete runtime evidence; source code or a changelog alone does not prove success.
- ALWAYS run the relevant behavior after a fix through Foundation MCP (for automations, run it and inspect the entity created after the fix); static review alone is insufficient.
- ALWAYS validate UI through the Codex integrated browser with a visible interaction and rendered result; keep it in the background by default and set a 1440×900 viewport (laptop/MacBook reference), bringing it forward only when the user asks to watch. NEVER use Safari or another standalone browser, or claim success from a screenshot/accessibility tree alone.
- ALWAYS verify relation fields (including inverse relations) load bounded cursor/limit pages, expose available totals/page state and load-more, and preserve ordering after pagination and refresh; NEVER accept eager full-collection loading.
- ALWAYS refresh or reload the integrated browser for visual validation without asking for confirmation each time; NEVER use Safari.
- ALWAYS ask which specific personal data may appear in public-facing screenshots when a real capture would expose it.
- ALWAYS update each AcceptanceCriterion to the verified result immediately, then read back every criterion and the parent status before reporting.
- NEVER mark an unverified or blocked criterion Completed; keep the parent in QA only while the validation pass is actively running.
- ALWAYS verify QA changelog writes via readback; if a property view truncates, search for the value before treating it as absent.
- ALWAYS run user-authorized representative ingestion fixtures and compare expected ontology facts with explicit numeric/date tolerances; keep personal content out of reports.
- ALWAYS report a concrete blocker and next action when required evidence cannot be obtained; never imply a visual check passed without seeing the result.
