---
name: automation-create
description: Design, create, or configure Foundation BPMN automations and their nodes, control classes, and sequence flows.
---

# Create or configure a Foundation automation

Use the live ontology as the source of truth. Before modeling, inspect relevant classes with `describe_class`; inspect existing individuals or automations with `describe_individual`, `search`, and `get_automation` to avoid duplicate nodes and learn the current graph. The base ontology is derived from the active ontology; do not treat a base seed or this skill as newer than the live schema.

For a Foundation product delivery, follow `.agents/skills/product-govern/SKILL.md` for linked Feature/User Story/AC lifecycle and readback. Automation definition, control-instance, and run statuses are separate; use the live status options for each relevant class and never treat them as a substitute for product-record status.

## Model the run state

- Every executable `foundation:Automation` needs `foundation:controlClass`. Choose a domain class when the run's main output is that domain entity. When the run processes existing entities, use a purpose-built context class under `foundation:AutomationExecutionControl`, with properties for results the flow must share.
- Treat the one control instance created per run as shared state. Nodes can write their return through `foundation:outputProperty`; Rhai can read/write it through the OWL bridge, while Handlebars templates read it from `self`. Use the immediate previous-node input only for a one-step handoff.
- Check each live class's required properties and allowed statuses before creating or changing individuals. Include `foundation:hasStatus` using a status allowed by that class; do not assume a universal status IRI.
- Delegate new classes, properties, formulas, aggregations, or query semantics to the ontology modeling owner. Build against an agreed schema instead of inventing calculations in workflow code.

## Choose nodes and wire the graph

Prefer the least costly node that correctly implements the behavior: an existing query/calculation property, then deterministic Rhai `automation_CodeTask`, then `automation_TemplateTask` for deterministic formatting, then `automation_AgentTask` only for reasoning or language work. Use `automation_RequestTask` for HTTP and `automation_NOVAMessageTask` for a message to NOVA. Never use an AgentTask just to search and compile facts.

Use concrete `foundation:automation_*` classes from the current schema, not abstract `bpmn_*` classes. The live model includes StartEvent, TimerStartEvent, EndEvent, CodeTask, TemplateTask, AgentTask, RequestTask, NOVAMessageTask, Gateway, SubProcess, SequenceFlow, and TimerEventDefinition. Confirm a subtype and its properties from the current schema before instantiating it. Every node and sequence flow belongs to its container through `foundation:partOfProcess` on the child. Connect flows with `foundation:sourceRef` and `foundation:targetRef`; set `foundation:conditionExpression` for gateway branches and keep expressions within the live supported syntax. For timers, verify the current timer schema; the live timer definition uses a six-field `foundation:timeCycle` and is linked from a timer start event via `foundation:eventDefinition`.

For Rhai, read the current `automation_CodeTask` schema and validator behavior before scripting. Rhai is not JavaScript. Common bridge calls include `ctx_get("self")`, `owl_get_property`, `owl_set_property`, `owl_assert`, and `mcp`; use only helpers currently supported by the runtime. Keep CodeTask deterministic and within validator/runtime limits. Put AgentTask instructions in the schema-defined instructions property, not in a comment.

## Validate before handoff

Call `get_automation` after building or editing the graph. Check that the control class, every node's `partOfProcess`, all sequence-flow endpoints, branch conditions, input/output properties, and required statuses agree with the live schemas. Explain any unverified runtime assumption. Do not run the automation as part of creation unless the user separately authorizes execution. A `dry_run` intercepts writes made through the Rhai/script bridge, but the engine may still persist control instances or iterations, and AI, HTTP, MCP tool, or other external effects may still occur; do not assume every ontology write path is intercepted.

## Data Sync transformations

For Data Sync, design the configured transformation Automation to receive and transform one RawDataRecord per execution. Data Sync selects eligible records and owns per-item retries; do not create a separate Automation to select batches or a parallel transformation queue. Follow the [ingestion processing standard](../ingestion-process/SKILL.md) and the live product contract.
