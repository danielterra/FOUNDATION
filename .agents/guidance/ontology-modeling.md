# Ontology Modeling Guidance

Read for schema design, entity identity, ontology tools, or Foundation product-domain terms. Include this guide for architect, backend, product-owner, and runtime-agent tasks when ontology meaning is relevant.

## Modeling rules
- ALWAYS model through classes, properties, and individuals in the live ontology via MCP; use only IRIs returned by `search` or `describe_*`.
- ALWAYS distinguish concrete occurrences and records from reusable categories; select a class only when its meaning and properties match the source facts.
- ALWAYS search domain synonyms and inspect candidate definitions, superclasses, properties, ranges, and examples before extending the best-fitting class or creating a new one.
- NEVER create Foundation backlog, bug, task, or test-case records for behavior confined to one configured application; configure it in that application's ontology, automation, or semantic widget.
- ALWAYS store AI-created widget component schemas and examples as ontology individuals; keep `foundation:WidgetType.widgetUsageNote` as a short pointer and retrieve the catalog on demand.

## Foundation vocabulary
- ALWAYS use `foundation:Persona` for end-user personas (João, Daniel, AI Agent) and keep development-process roles out of the product ontology.
- ALWAYS use `foundation:Blackboard`, `foundation:Conversation`, `foundation:AIConversationMessage`, and `foundation:AINotification` for chat and canvas concepts.
- ALWAYS pass a `foundation:Blackboard` IRI as `blackboard_iri` to `add_widget_to_blackboard`; omit it to use DefaultBlackboard. Resolve a conversation's board as `foundation:Blackboard_for_<conversation IRI with ':' replaced by '_'>`.
- ALWAYS keep `foundation:MCPTool.foundation:functionName` identical to the Rust `ToolTemplate.name`; otherwise AgentTask may omit the tool.
- Reconcile each MCP tool with its registered runtime name, description, request envelope, and handler response. Keep verified nested parameter constraints. Express runtime-resolved directories with named placeholders in the shared ontology.
- ALWAYS model `foundation:WidgetType` with its `widgetTypeId`, supported class, default width/height, and usage note.
- ALWAYS use `foundation:Automation`, `foundation:WorkflowExecution`, `foundation:StepExecution`, and `foundation:Task` for workflow concepts.
- ALWAYS reserve `foundation:SoftwareAgent` for product-side personas such as NOVA and Automator; development roles are tooling, never ontology individuals.
- ALWAYS use `foundation:Project`, `foundation:SoftwareFeature`, `foundation:UserStory`, and `foundation:ArchitectureDecisionRecord` for reusable Foundation product planning. Name Features with at most three noun-based words. Give each User Story a concise persona-and-action `rdfs:label` and record the outcome and benefit separately in `foundation:capability` and `foundation:benefit`.

## Feature plan records

- Use `foundation:partOfProduct` for the product whose audience and problem the Feature serves. Record dependencies separately when Desktop consumes a Core toolkit capability.
- Load the Feature, sibling stories, linked ACs, and current plan through MCP. Page every relation used as input. Record the story/AC scope and approval in existing changelogs. Use the immutable fact history for revisions.
- Treat existing `foundation:implementationPlan` prose as historical context. Use the structured UX and architecture records linked to the Feature for current planning and approvals.
- Use the individual's IRI as its identity. Match an existing type or method by its Feature, owner or module, and source before editing. Create an IRI for a genuinely new contract only.
- Model types as `foundation:MetaClass`, fields as `foundation:MetaField`, functions or methods as `foundation:MetaFunction`, and named inputs as `foundation:MetaParameter`. Link top-level types and functions through `foundation:partOfFeature`, attach members with `foundation:designOwningType`, and attach inputs with `foundation:designParameterOf`. For a free function record its module in `foundation:designModulePath`.
- Store responsibility, field type, return type, and caller-visible failure when the contract needs it. Use `designReferencedType` or `designReferencedReturnType` when an existing MetaClass expresses the relationship. Use the parameter label and an applicable reference. Parameter positions and standalone parameter type strings are outside the model. Verify required fields and allowed statuses on the live class.
- Keep approved UX records on the same Feature. Link `UXInteraction`, `UXComponent`, and `UXToken` via `partOfFeature`. Link `UXState` and `UXInformation` through the interaction or component properties. Resolve the live schema before proposing record changes.
- Specify interaction triggers, inputs and outputs, source and result states, components, and covered criteria as applicable. Specify component intent, variants, states and tokens; use the canonical catalog for existing definitions. Record state conditions and feedback, information meaning, and token role. Link an interaction to its supporting technical contract with `designSupportedByFunction` when applicable.
- Use `hasStatus` for the design lifecycle. Draft for a new proposal, Approved for an accepted new contract, Pending Change for an existing contract awaiting a confirmed change or removal, Implemented for verified code, and Removed for confirmed removal. Follow class-specific allowed statuses for child records. Record the pending operation and its scope with the approval history. Keep unchanged implemented records intact.
- Use `foundation:SoftwareSourceFile` for production code inventory. Identify one file by repository IRI and repository-relative path. Store its observed revision, SHA-256 digest, and working-tree change flag. When a verified path is deleted, retain its IRI and last content fingerprint and set its status to Removed. Link contracts with `designSourceFile`, files to relevant Features with `partOfFeature`, and files to stories with `sourceSupportsStory` when distinct evidence justifies the link. Keep validation evidence at the AC level.
- Use the Feature view as a validation scenario for `semantic_json_render`, bound to the exact `SoftwareFeature` individual. Compose `Information` for Feature facts, `Records` for incoming User Stories with supported sorting and pagination, and `RelationshipDiagram` for the class diagram derived from the graph. Persist the contracts and relationships as ontology records. Use prose or an additional diagram only when it materially clarifies an approval decision, dependency, or runtime flow.
