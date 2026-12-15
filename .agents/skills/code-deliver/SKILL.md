---
name: code-deliver
description: Deliver completed FOUNDATION changes from review and fixes through artifact cleanup, commit, and push. Use for reviewed package delivery.
---

# Code Delivery

Read [DevOps guidance](../../guidance/devops.md) and `AGENTS.md`. The orchestrator coordinates DevOps review, developer corrections, and focused validation by the primary agent. Keep releases, tags, PR merges, and deployment in their separately authorized workflows.

## Scope and authorization

Inspect the branch, upstream, `git status --short`, and `git diff --stat HEAD`. Verify the work branch and version destination. Review a requested PR or branch range read-only unless its write actions were authorized. Review-only, commit-only, and push-only requests authorize only their requested actions. If the user requested delivery after development, continue directly when the work passes its applicable checks and primary-agent validation. When invoked by `userstory-implement`, `feature-implement`, or `bug-fix` after the primary agent approves the completed work, deliver the approved package once to the version branch. Do not request confirmation again.

## Delivery scope

Each session or package uses a descriptive work branch based on the version branch. Review and deliver only that package to the version branch. Preserve unrelated WIP and unpublished commits. Verify the outgoing range before pushing; stop if it contains unreviewed changes. Never force-push. Bug packages require focused unit tests; reuse valid evidence without an additional validation round.

## Review and correct

- For a Foundation product delivery, use the primary agent’s validation handoff to review affected Feature contract IRIs, source links, and AC evidence against the delivered diff. Review applicable `@story`, `@ac`, and `@traceability-gap` markers at the affected production boundaries using `.agents/guidance/developer-fullstack.md`. Route historical gaps and marker mismatches to the primary agent for reconciliation. Verify approved scope and linked criteria for newly delivered behavior.
- Inspect the complete authorized diff and relevant call sites. Check layer boundaries (`Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`), domain-neutral Core, current-fact reads including retractions, migration and compatibility risks, security, and justified dependencies. Use the applicable role guides linked from `AGENTS.md`. Prefer project APIs for ontology reads and writes. Check for dead code, unjustified suppressions, and needless wrappers or shims.
- Report actionable findings as blockers, warnings, or suggestions. For end-to-end delivery, route confirmed in-scope defects to the owning developer, group the fixes, and review the resulting diff. Escalate a material scope change to the orchestrator. For review-only requests, report findings without changing the diff. Say when the review is clean.
- Run `cargo check --manifest-path src-tauri/Cargo.toml` for Foundation Rust or manifest changes, relevant Core checks for Core changes, and `npm run check` for Svelte or TypeScript changes. Attribute results to the exact reviewed inputs. For a PR not checked out locally, use CI evidence for the exact reviewed head or report the checks as unverified. Reuse valid checks and rerun those invalidated by edits. Treat failing required checks as blockers. Follow [product workflow](../../guidance/product-workflow.md) for affected acceptance criteria and focused validation by the primary agent. If a correction invalidates earlier acceptance evidence or changes a recorded contract or source path, get the affected validation and ontology readback from the primary agent before staging.

## Clean delivery artifacts

Before staging, identify reproducible artifacts from this and earlier deliveries, including temporary fixtures, build reports, benchmark outputs, and superseded incremental generations or build targets. Remove only explicit paths confirmed to be unused by the managed app, Cargo, tests, or concurrent work. Keep the canonical development cache and any shared or active artifacts. Preserve source files, user data, databases, credentials, configuration, and unknown files. Avoid blanket `git clean` or `cargo clean`. Report removed artifacts, space reclaimed when measurable, and artifacts retained because ownership or use was uncertain.

## Commit and push

- Return the verified commit revision for each delivered repository and the changed production paths. The primary agent updates and reads back the affected source records from the final Git blobs, using that revision and a committed snapshot flag.

- Stage only reviewed package changes. Inspect the staged diff and run `git diff --cached --check`. Preserve concurrent changes.
- Follow recent English conventional subjects, such as `fix(widget): preserve layout during refresh`. Keep the subject imperative and concise. Use a body when the reason needs context. Keep hooks enabled. If a hook fails, fix the issue and retry a new commit attempt. Amend only with explicit authorization.
- Desktop delivery may pin only a Core revision already published to the Core remote. Verify the revision in both the manifest and lockfile and check that a local override does not mask the pinned dependency. Deliver the Desktop package to its version branch only.
- This skill never promotes or merges Core into `main`. Prepare a separate Core pull request for the decoupled package, checking compatibility and focused unit tests against current Core `main`. Merging that pull request requires Daniel's explicit approval.
- Push only the reviewed, authorized commit range to the verified remote and branch. Stop for divergence or unexpected outgoing commits. Preserve history and avoid force-pushing. Confirm the resulting commit on the remote and report the commit ID, target, checks, and cleanup outcome. Report any action whose authorization or validation remains pending.
- This skill never merges into `main`, merges a pull request, or deploys as part of routine User Story delivery. Those actions remain gated by an explicit user command.
