---
name: code-deliver
description: Deliver completed FOUNDATION changes from review and fixes through artifact cleanup, commit, and push. Use for end-of-development delivery or a requested review, commit, or push of the current branch.
---

# Code Delivery

Read [DevOps guidance](../../guidance/devops.md) and `AGENTS.md`. The orchestrator coordinates DevOps review, developer corrections, and focused validation by the primary agent. Keep releases, tags, PR merges, and deployment in their separately authorized workflows.

## Scope and authorization

Inspect the branch, upstream, `git status --short`, and `git diff --stat HEAD`. Stay on the current branch and verify the push destination. Review a requested PR or branch range read-only unless its write actions were authorized. Review-only, commit-only, and push-only requests authorize only their requested actions. If the user requested delivery after development, continue directly when the work passes its applicable checks and primary-agent validation. When invoked by `userstory-implement`, `feature-implement`, or `bug-fix` after the primary agent approves the completed work, the user's standing authorization covers this skill's review, in-scope fixes, safe artifact cleanup, commit, and push of the whole working tree on the current branch; do not request confirmation again. Run it once for that delivery. Do not narrow the commit to the latest story, feature, or bug.

## Delivery scope

- At invocation, snapshot all staged, unstaged, untracked, and unpublished project changes.
- **Deliver the complete snapshot together by default, including work beyond the latest Feature/User Story. Never narrow delivery to only the most recent task.** The user has authorized this standing behavior for every code-delivery run.
- Review the complete snapshot, fix confirmed defects, and include all reviewed project changes in the commit and push. Do not split mixed files or preserve changes merely because they belong to other work.
- Preserve changes created after the invocation snapshot. Exclude protected data/secrets and files confirmed to be outside project delivery; document each exclusion.

## Review and correct

- For a Foundation product delivery, use the primary agent’s validation handoff to review affected Feature contract IRIs, source links, and AC evidence against the delivered diff. Review applicable `@story`, `@ac`, and `@traceability-gap` markers at the affected production boundaries using `.agents/guidance/developer-fullstack.md`. Route historical gaps and marker mismatches to the primary agent for reconciliation. Verify approved scope and linked criteria for newly delivered behavior.
- Inspect the complete authorized diff and relevant call sites. Check layer boundaries (`Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`), domain-neutral Core, current-fact reads including retractions, migration and compatibility risks, security, and justified dependencies. Use the applicable role guides linked from `AGENTS.md`. Prefer project APIs for ontology reads and writes. Check for dead code, unjustified suppressions, and needless wrappers or shims.
- Report actionable findings as blockers, warnings, or suggestions. For end-to-end delivery, route confirmed in-scope defects to the owning developer, group the fixes, and review the resulting diff. Escalate a material scope change to the orchestrator. For review-only requests, report findings without changing the diff. Say when the review is clean.
- Run `cargo check --manifest-path src-tauri/Cargo.toml` for Foundation Rust or manifest changes, relevant Core checks for Core changes, and `npm run check` for Svelte or TypeScript changes. Attribute results to the exact reviewed inputs. For a PR not checked out locally, use CI evidence for the exact reviewed head or report the checks as unverified. Reuse valid checks and rerun those invalidated by edits. Treat failing required checks as blockers. Follow [product workflow](../../guidance/product-workflow.md) for affected acceptance criteria and focused validation by the primary agent. If a correction invalidates earlier acceptance evidence or changes a recorded contract or source path, get the affected validation and ontology readback from the primary agent before staging.

## Clean delivery artifacts

Before staging, identify reproducible artifacts from this and earlier deliveries, including temporary fixtures, build reports, benchmark outputs, and superseded incremental generations or build targets. Remove only explicit paths confirmed to be unused by the managed app, Cargo, tests, or concurrent work. Keep the canonical development cache and any shared or active artifacts. Preserve source files, user data, databases, credentials, configuration, and unknown files. Avoid blanket `git clean` or `cargo clean`. Report removed artifacts, space reclaimed when measurable, and artifacts retained because ownership or use was uncertain.

## Commit and push

- Return the verified commit revision for each delivered repository and the changed production paths. The primary agent updates and reads back the affected source records from the final Git blobs, using that revision and a committed snapshot flag.

- Stage the complete reviewed invocation snapshot. Inspect the full staged diff, run `git diff --cached --check`, and exclude secrets and generated artifacts. Do not use path-limited commits or isolate hunks to deliver only one story. Stage reviewed new project files as well. Verify that post-snapshot concurrent changes remain untouched.
- Follow recent English conventional subjects, such as `fix(widget): preserve layout during refresh`. Keep the subject imperative and concise. Use a body when the reason needs context. Keep hooks enabled. If a hook fails, fix the issue and retry a new commit attempt. Amend only with explicit authorization.
- For coordinated Core and app changes, commit Core separately and make the authorized Core revision available to the app's remote before pushing the app pin. Verify the intended revision in both the manifest and lockfile and check that a local override does not mask the pinned dependency.
- Push only the reviewed, authorized commit range to the verified remote and branch. Stop for divergence or unexpected outgoing commits. Preserve history and avoid force-pushing. Confirm the resulting commit on the remote and report the commit ID, target, checks, and cleanup outcome. Report any action whose authorization or validation remains pending.
- This skill never merges into `main`, merges a pull request, or deploys as part of routine User Story delivery. Those actions remain gated by an explicit user command.
