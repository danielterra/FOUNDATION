# Runtime Agent Guidance

Read before changing AI agent prompts, tool contracts, or runtime configuration. Include `.agents/guidance/ontology-modeling.md` whenever ontology concepts or schemas are involved.

## Prompt and tool configuration
- ALWAYS update ontology-backed agent properties through `replace_property_values`; changes take effect immediately.
- ALWAYS store each product-side agent persona prompt in `foundation:basePrompt`, concatenated after the base prompt.
- ALWAYS store ontology calculation-modeling principles in the Ontologist's prompt; NOVA delegates schema-level calculations to the Ontologist, while Automator uses modeled properties and executes BPMN workflows.
- ALWAYS express mandatory tool-call fields in the tool `input_schema.required`, not only in prose prompts.
- ALWAYS load the base prompt from `foundation:DefaultSystemPromptSetting` → `foundation:settingValue`, through `load_base_system_prompt(conn)` in `src-tauri/src/commands/chat/settings.rs`, used by `load_agent_config` and AgentTask/Task executors; NEVER hardcode it.
- ALWAYS use an empty string when a setting is missing.
