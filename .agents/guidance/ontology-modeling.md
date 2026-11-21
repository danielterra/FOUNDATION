# Ontology Modeling Guidance

Read for schema design, entity identity, ontology tools, or Foundation product-domain terms. Include this guide for architect, backend, product-owner, and runtime-agent tasks when ontology meaning is relevant.

## Modeling rules
- ALWAYS model through classes, properties, and individuals in the live ontology via MCP; use only IRIs returned by `search` or `describe_*`.
- ALWAYS distinguish concrete occurrences and records from reusable categories; select a class only when its meaning and properties match the source facts.
- ALWAYS search domain synonyms and inspect candidate definitions, superclasses, properties, ranges, and examples before extending the best-fitting class or creating a new one.
- NEVER create Foundation backlog, bug, task, test-case, or QA records for behavior confined to one configured application; configure it in that application's ontology, automation, or semantic widget.
- ALWAYS store AI-created widget component schemas and examples as ontology individuals; keep `foundation:WidgetType.widgetUsageNote` as a short pointer and retrieve the catalog on demand.

## Foundation vocabulary
- ALWAYS use `foundation:Persona` for end-user personas (João, Daniel, AI Agent) and keep development-process roles out of the product ontology.
- ALWAYS use `foundation:Blackboard`, `foundation:Conversation`, `foundation:AIConversationMessage`, and `foundation:AINotification` for chat and canvas concepts.
- ALWAYS pass a `foundation:Blackboard` IRI as `blackboard_iri` to `add_widget_to_blackboard`; omit it to use DefaultBlackboard. Resolve a conversation's board as `foundation:Blackboard_for_<conversation IRI with ':' replaced by '_'>`.
- ALWAYS keep `foundation:MCPTool.foundation:functionName` identical to the Rust `ToolTemplate.name`; otherwise AgentTask may omit the tool.
- ALWAYS model `foundation:WidgetType` with its `widgetTypeId`, supported class, default width/height, and usage note.
- ALWAYS use `foundation:Automation`, `foundation:WorkflowExecution`, `foundation:StepExecution`, and `foundation:Task` for workflow concepts.
- ALWAYS reserve `foundation:SoftwareAgent` for product-side personas such as NOVA and Automator; development roles are tooling, never ontology individuals.
- ALWAYS use `foundation:Project`, `foundation:SoftwareFeature`, `foundation:UserStory`, and `foundation:ArchitectureDecisionRecord` for reusable Foundation product planning; name Features with at most three noun-based words and User Stories as “Como [persona] quero [capability] para [benefit]”.
