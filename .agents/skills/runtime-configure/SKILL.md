---
name: runtime-configure
description: "Configure ontology-backed runtime prompts, model-base prompts, and MCP tool contracts."
---

# Runtime Configuration Skill

Use before changing runtime prompts, tool contracts, or configuration. Also use `.agents/skills/ontology-model/SKILL.md` when ontology concepts or schemas are involved.

When runtime configuration implements or changes a Foundation Feature/User Story, follow `.agents/skills/development-govern/SKILL.md` for linked AC implementation states, approval gates, and primary-agent final status/evidence. Configuration or runtime state is not a substitute for product-record status.

## Prompt and tool configuration
- ALWAYS update ontology-backed agent properties through `replace_property_values`; changes take effect immediately.
- ALWAYS store each product-side agent persona prompt in `foundation:basePrompt`, concatenated after the base prompt.
- ALWAYS store ontology calculation-modeling principles in the Ontologist's prompt; NOVA delegates schema-level calculations to the Ontologist, while Automator uses modeled properties and executes BPMN workflows.
- For a restricted Automator, install the task guard first. Before adding `define_class` and `define_property` to its existing `allowedTools`, verify one Completed `foundation:SoftwareSetting` with `settingKey` equal to `automationControlModeling:<full agent IRI>` and string `settingValue` equal to `foundation:AutomationExecutionControl`. Keep `restrictTools` true. Verify the effective task catalog and rejection of unrelated schema. Revoke both grants before removing the binding or reverting to an older runtime.
- ALWAYS express mandatory tool-call fields in the tool `input_schema.required`, not only in prose prompts.
- ALWAYS load the base prompt from `foundation:DefaultSystemPromptSetting` → `foundation:settingValue`, through `load_base_system_prompt(conn)` in `src-tauri/src/commands/chat/settings.rs`, used by `load_agent_config` and AgentTask/Task executors; NEVER hardcode it.
- ALWAYS use an empty string when a setting is missing.
