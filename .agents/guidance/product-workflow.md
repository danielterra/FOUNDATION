# Product Workflow Guidance

Use this guide when planning or changing Foundation Features, User Stories, Acceptance Criteria, or their statuses.

## Status lifecycle

- New or changed Acceptance Criteria start as `foundation:Pending`.
- The assigned developer sets `foundation:Status_1796152263544` (Em Desenvolvimento) when work starts and `foundation:Status_1796152263613` (Implementado) after implementation and required developer checks. The developer records concise evidence and reads back each status.
- After handoff, the primary Codex agent reviews the delivered evidence and performs a quick, risk-based validation of the main user outcome. The primary agent alone sets each AC to `foundation:Completed`, `foundation:Rejected`, or `foundation:Blocked`, records evidence, and reads back the result.
- Keep the User Story `foundation:InProgress` while implementation and primary validation are underway. Set it to `foundation:Completed` only when every in-scope AC is Completed and required checks pass; set it to `foundation:Status_1773581282341` (Mudança Pendente) when a fix is needed; use `foundation:Blocked` only for an external blocker.
- Return a Completed story to Mudança Pendente before planning if an AC changes. Reopen a Feature only when evidence shows its delivered success criteria are incomplete.
- Confirm explicit delivery scope before completing a Feature; membership alone does not prove scope.

## Validation standard

- Validate the central user-visible behavior first with the shortest reliable path. Prefer a focused smoke check in the running local app for complex workflows; use fast targeted tests when they give cheaper, clearer evidence.
- Do not spend time on exhaustive edge cases by default. Add depth when a failure is observed or the change affects data integrity, security, migration, persistence, or another material risk.
- For UI work, the developer inspects the built app before handoff; the primary agent checks the main visual AC in the integrated browser, never Safari.
- Record evidence in the relevant AC/story changelog, persist final status, and read it back. Code, builds, and implementation notes alone do not prove behavior.
- If the integrated browser or an external dependency prevents the primary check, record the concrete blocker and required action; do not claim completion.

## Product integrity

- Internal tooling/build maintenance that does not express user behavior does not need a Feature, User Story, or AC.
- Verify the Feature → User Story → AC graph through Foundation MCP before changing product scope or status. Enumerate the complete linked AC set; paginate capped relations.
- Keep product decisions with the primary Codex agent. Delegate architecture and implementation to their specialists; the developer returns the complete implementation report and evidence directly to the primary agent.
- Never infer Feature/User Story status from child status without verifying scope and evidence.
- Keep read-only integrity audits non-mutating.

## Ownership and delivery

- Primary agent: product scope, ontology records, approval of requirements, final validation, evidence, and final statuses.
- Architect: technical planning and decisions within approved scope.
- UX specialist: specifies new interface stories and revises the approved UX/UI contract whenever a requirement change or refinement alters visible behavior in an existing story. Owns the semantic Design System contract at specification level, including proposing reusable components and component/variant changes with intent, states, token roles, accessibility, and consumers. Only non-visual fixes can skip UX.
- Full-stack developer: owns the complete assigned implementation slice, investigates and fixes routine issues within scope, performs required checks and visual inspection, updates implementation AC statuses, and hands off directly to the primary agent.
- Support: investigates bugs and provides evidence; never changes code or closes bugs.
- DevOps: review, release, and delivery work under its own authorization rules.
- Keep one stable architecture handoff before implementation. The primary agent owns the post-development review; do not route routine discoveries through repeated planning/costura cycles.
- After the primary agent validates every in-scope AC and approves the User Story as Completed, run `$code-deliver` automatically. The user's standing authorization covers review, in-scope fixes, safe artifact cleanup, commit, and push on the current branch; do not ask for another delivery confirmation.
- Merging into `main`, merging a pull request, and deployment remain separate actions and require the user's explicit command.

## Quick fix

Use a quick fix only when a concrete defect violates an existing AC and the approved plan covers the correction. Keep the same Feature/US/AC, let the owning developer fix it, then have the primary agent perform focused validation. If the correction changes user-visible scope, architecture, data semantics, or security posture, update product records and replan first.
