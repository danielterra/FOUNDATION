# FOUNDATION Agent Instructions

## Operating model
- NOVA owns product discovery, product scope, and UX planning in Foundation.
- Codex reads the approved product and UX records from Foundation.
- Codex owns software architecture, repository inspection, implementation, and independent technical validation.
- Codex must report missing or conflicting product scope to NOVA or the user. Codex must not silently redefine product scope.
- The primary Codex agent owns its execution plan, technical review, and communication about development work.
- Iaia coordinates with Astra. Astra owns engineering, scope, dispatch, integration, and validation. Astra assigns bounded development to Luna in isolated task worktrees.
- Follow `.agents/skills/code-deliver/SKILL.md` for the canonical worktree, integration, and cleanup procedure. Only Astra integrates and runs Code Delivery. Only the coordinator operates the real app and data migrations.
- A `coder` must work within the assigned scope. It must report blockers and results to the primary agent.
- Keep task-specific procedures in self-contained skills.
- Write technical documentation in English.
- Use ASD-STE100 for prompts, skills, and user instructions. Use short, active sentences and common words. Define abbreviations. Use `must` for requirements, `should` for advice, and `may` for options. Keep commands, code, and ontology terms exact.
- Ask only necessary clarifying questions, one decision at a time.
- For complex decisions, save the draft in the ontology and set its review status. Show and verify the actual records on the default Foundation blackboard. Reuse widgets. Keep chat short. Apply edits to the same records. Remove a rejected draft only on request.
- Name skills with the `entity-action` pattern.
- Do not use project memory files (`memory/`, `MEMORY.md`); durable knowledge belongs in this file only when it is generic, otherwise in the relevant skill.

## Change and delivery safety
- Make precise changes within the requested scope and preserve unrelated user work.
- Do not create a release branch, stash, or reset without explicit user authorization.
- Keep merges into `main`, pull-request merges, releases, and deployments intentional; perform them only when explicitly requested.
- Surface material data-loss, security, migration, or fallback decisions before acting.
