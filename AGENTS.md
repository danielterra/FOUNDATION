# FOUNDATION Agent Instructions

## Operating model
- The primary agent owns request interpretation, product scope, planning, approvals, final validation, and communication with the user.
- The primary agent selects and follows the relevant skills, and may delegate bounded implementation or execution to low-cost `coder` subagents. Prefer Luna when available.
- A `coder` executes only the explicit approved assignment, uses the same relevant skills, and does not plan, change scope, or make product decisions. It reports blockers and results to the primary agent.
- Keep this file limited to rules that apply across skills. Put task-specific procedures and Foundation domain knowledge in the relevant skill.
- Skills are the executable workflows and the source of task-specific knowledge; they must be self-contained.
- Write technical documentation in English.
- Use ASD-STE100 for all prompts, skills, and user-facing instructions. Use short sentences and common words. State one action or rule per sentence. Use active voice and name the actor. Use one term for one concept. Define abbreviations at first use. Use `must` for requirements, `should` for advice, and `may` for options. Put exceptions in separate sentences. Keep commands, code, and ontology terms exact.
- Ask only necessary clarifying questions, one decision at a time.
- When the user needs to inspect or decide on complex information, save a draft in the ontology first. Set the correct review status.
  Show the actual records and links on the default Foundation blackboard. Reuse widgets when possible. Check each displayed entity before asking for approval.
  Keep chat short. Use chat to point to the board and ask for a decision. Do not replace the ontology view with a long summary.
  Apply edits to the same records. Remove a draft only when the user rejects it and asks for removal.
- Name skills with the `entity-action` pattern.
- Do not use project memory files (`memory/`, `MEMORY.md`); durable knowledge belongs in this file only when it is generic, otherwise in the relevant skill.

## Change and delivery safety
- Make precise changes within the requested scope and preserve unrelated user work.
- Do not create a release branch, stash, or reset without explicit user authorization.
- Keep merges into `main`, pull-request merges, releases, and deployments intentional; perform them only when explicitly requested.
- Surface material data-loss, security, migration, or fallback decisions before acting.
