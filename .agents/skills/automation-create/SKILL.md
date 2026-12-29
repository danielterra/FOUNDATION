---
name: automation-create
description: Design, create, or configure Foundation BPMN automations and their nodes, control classes, and sequence flows.
---

# Create or configure a Foundation automation

Use the live ontology as the source of truth. Inspect each relevant class with `describe_class`.
Inspect existing individuals and automations with `describe_individual`, `search`, and `get_automation`.
Use these reads to avoid duplicate nodes and to learn the current graph. The base ontology comes from the active ontology. Do not treat a base seed or this skill as newer than the live schema.

For a Foundation product delivery, follow `.agents/skills/development-govern/SKILL.md` for linked Feature/User Story/AC lifecycle and readback. Automation definition, control-instance, and run statuses are separate; use the live status options for each relevant class and never treat them as a substitute for product-record status.

## Model the run state

- Every executable `foundation:Automation` needs `foundation:controlClass`. Choose a domain class when the run's main output is that domain entity. When the run processes existing entities, use a purpose-built context class under `foundation:AutomationExecutionControl`, with properties for results the flow must share.
- Treat the one control instance created per run as shared state. Nodes can write their return through `foundation:outputProperty`; Rhai can read/write it through the OWL bridge, while Handlebars templates read it from `self`. Use the immediate previous-node input only for a one-step handoff.
- Check each live class's required properties and allowed statuses before creating or changing individuals. Include `foundation:hasStatus` using a status allowed by that class; do not assume a universal status IRI.
- Reuse a suitable control and its properties first. For an authorized automation task, a scoped Automator can create a necessary new direct subclass of `foundation:AutomationExecutionControl` and new properties whose sole domain is that control in the same execution. Use one typed fact per property, with a scalar datatype or a reference to an existing class. Re-read the definitions before wiring the workflow.
- Keep existing schema, system classes and unrelated data intact. Report domain changes, changes to existing controls, queries, formulas and aggregations to the coordinator for the Ontologist.

## Choose nodes and wire the graph

Choose the least costly node that implements the behavior correctly. First, use an existing query or calculated property. Next, use a deterministic Rhai `automation_CodeTask`. Use `automation_TemplateTask` for deterministic formatting. Use `automation_AgentTask` only for reasoning or language work. Use `automation_RequestTask` for HTTP. Use `automation_NOVAMessageTask` to send a message to NOVA. Do not use an AgentTask only to search and compile facts.

Use concrete `foundation:automation_*` classes from the current schema. Do not use abstract `bpmn_*` classes.
The live model includes StartEvent, TimerStartEvent, EndEvent, CodeTask, TemplateTask, AgentTask, RequestTask, NOVAMessageTask, Gateway, SubProcess, SequenceFlow, and TimerEventDefinition. Check the subtype and its properties before you create an instance.
Set `foundation:partOfProcess` on every node and sequence flow. Set `foundation:sourceRef` and `foundation:targetRef` on each flow. Set `foundation:conditionExpression` on gateway branches. Use only syntax that the live schema supports.
Check the live timer schema. The current timer definition uses a six-field `foundation:timeCycle`. Link it to a timer start event with `foundation:eventDefinition`.

For Rhai, read the current `automation_CodeTask` schema and validator behavior before scripting. Rhai is not JavaScript. Common bridge calls include `ctx_get("self")`, `owl_get_property`, `owl_set_property`, `owl_assert`, and `mcp`; use only helpers currently supported by the runtime. Keep CodeTask deterministic and within validator/runtime limits. Put AgentTask instructions in the schema-defined instructions property, not in a comment.

## Validate before handoff

Call `get_automation` after you build or edit the graph. Check the control class, node membership, flow endpoints, branch conditions, input/output properties, and required statuses against the live schemas. State each runtime assumption that you did not verify.
Do not run the automation during creation unless the user authorizes execution. A `dry_run` intercepts writes through the Rhai/script bridge. The engine can still save control instances or iterations. AI, HTTP, MCP, and other external effects can also occur. Do not assume that `dry_run` intercepts every write path.

## Data Sync transformations

For Data Sync, design the configured transformation Automation to receive and transform one RawDataRecord per execution. Data Sync selects eligible records and owns per-item retries; do not create a separate Automation to select batches or a parallel transformation queue. Follow the [ingestion processing standard](../ingestion-process/SKILL.md) and the live product contract.
