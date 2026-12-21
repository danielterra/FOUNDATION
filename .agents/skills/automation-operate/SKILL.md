---
name: automation-operate
description: Inspect, validate, and execute existing Foundation automations, including timer state and run results.
---

# Inspect and operate a Foundation automation

Use `get_automation` to inspect the complete graph before changing or running it. Use `describe_class` for the current schemas and `describe_individual` for the automation, its timer, control instances, and execution records as needed. Check the live status options and required properties; do not infer that a configured, active, or paused automation has actually run.

For a Foundation product delivery, use `.agents/skills/product-govern/SKILL.md` for linked Feature/User Story/AC status ownership and readback. Automation and execution-record statuses follow their own live schemas and do not establish product completion.

## Before execution

1. Confirm the intended automation IRI, input requirement, control class, graph wiring, node types, and current status from the live ontology.
2. Identify effects across the whole graph. CodeTask scripts can call MCP tools; RequestTask can make HTTP requests; AgentTask can invoke AI; NOVAMessageTask sends a message. `dry_run` intercepts writes made through the Rhai/script bridge, but the engine may still persist control instances or iterations, and AI, HTTP, MCP tool, or other external effects may still occur. Do not assume ontology writes from every path are intercepted. Treat dry-run as potentially side-effecting and do not run it without authorization when any node can cause such effects.
3. Check timer configuration and pause status separately from manual execution. Do not trigger a manual run merely to test a timer; inspect scheduler/run evidence instead.
4. Run only with explicit authorization for the actual execution and its likely external effects. Pass `input_iri` only when the automation requires the intended input. Do not use personal entities as test inputs unless the user explicitly directs that use.

`run_automation` starts asynchronously. A successful tool response confirms only that the run was started, not that it completed or succeeded. Follow the resulting `foundation:WorkflowExecution` and `foundation:StepExecution` records through supported ontology tools. Report status, step summaries/outputs, timestamps, and errors without exposing unrelated personal data. Distinguish a failed step, a completed run, a still-running run, and absence of execution evidence.

When modifying an automation, preserve unrelated graph structure. Re-read it with `get_automation` afterward and verify node membership, sequence-flow endpoints and conditions, control class, input/output properties, statuses, and timer links against the live schema. Do not change formulas or query semantics as a workflow-only adjustment; route schema changes to ontology modeling.
