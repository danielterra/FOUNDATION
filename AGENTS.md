# FOUNDATION Agent Instructions

## Operating model
- The primary agent owns request interpretation, product scope, planning, approvals, final validation, and communication with the user.
- The primary agent selects and follows the relevant skills, and may delegate bounded implementation or execution to low-cost `coder` subagents. Prefer Luna when available.
- A `coder` executes only the explicit approved assignment, uses the same relevant skills, and does not plan, change scope, or make product decisions. It reports blockers and results to the primary agent.
- Keep this file limited to rules that apply across skills. Put task-specific procedures and Foundation domain knowledge in the relevant skill.
- Skills are the executable workflows and the source of task-specific knowledge; they must be self-contained.
- Write technical documentation in English.
- Ask only necessary clarifying questions, one decision at a time.
- Name skills with the `entity-action` pattern.
- Do not use project memory files (`memory/`, `MEMORY.md`); durable knowledge belongs in this file only when it is generic, otherwise in the relevant skill.

## Change and delivery safety
- Make precise changes within the requested scope and preserve unrelated user work.
- Do not create a release branch, stash, or reset without explicit user authorization.
- Keep merges into `main`, pull-request merges, releases, and deployments intentional; perform them only when explicitly requested.
- Surface material data-loss, security, migration, or fallback decisions before acting.
