---
name: code-deliver
description: Deliver completed FOUNDATION changes from review and fixes through artifact cleanup, commit, and push. Use for end-of-development delivery or a requested review, commit, or push of the current branch.
---

# Code Delivery

Read [DevOps guidance](../../guidance/devops.md) and `AGENTS.md`. The orchestrator coordinates DevOps review, developer corrections, and independent QA. Keep releases, tags, PR merges, and deployment in their separately authorized workflows.

## Scope and authorization

Inspect the branch, upstream, `git status --short`, and `git diff --stat HEAD`. Identify the intended working-tree, staged, untracked, and unpublished changes before acting. Stay on the current branch, preserve unrelated edits and staging, and verify the push destination. Review a requested PR or branch range read-only unless its write actions were authorized. An explicit end-to-end delivery request authorizes the commit and push within that scope. Review-only, commit-only, and push-only requests authorize their requested actions. If the user requested delivery after development, continue directly when the work passes its applicable checks and QA.

## Review and correct

- Inspect the complete authorized diff and relevant call sites. Check layer boundaries (`Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`), domain-neutral Core, current-fact reads including retractions, migration and compatibility risks, security, and justified dependencies. Use the applicable role guides linked from `AGENTS.md`. Prefer project APIs for ontology reads and writes. Check for dead code, unjustified suppressions, and needless wrappers or shims.
- Report actionable findings as blockers, warnings, or suggestions. For end-to-end delivery, route confirmed in-scope defects to the owning developer, group the fixes, and review the resulting diff. Escalate a material scope change to the orchestrator. For review-only requests, report findings without changing the diff. Say when the review is clean.
- Run `cargo check --manifest-path src-tauri/Cargo.toml` for Foundation Rust or manifest changes, relevant Core checks for Core changes, and `npm run check` for Svelte or TypeScript changes. Attribute results to the exact reviewed inputs. For a PR not checked out locally, use CI evidence for the exact reviewed head or report the checks as unverified. Reuse valid checks and rerun those invalidated by edits. Treat failing required checks as blockers. Follow [product workflow](../../guidance/product-workflow.md) for affected acceptance criteria and independent QA. Delivery checks do not substitute for QA evidence.

## Clean delivery artifacts

Before staging, identify reproducible artifacts from this and earlier deliveries, including temporary fixtures, build reports, benchmark outputs, and superseded incremental generations or build targets. Remove only explicit paths confirmed to be unused by the managed app, Cargo, tests, or concurrent work. Keep the canonical development cache and any shared or active artifacts. Preserve source files, user data, databases, credentials, configuration, and unknown files. Avoid blanket `git clean` or `cargo clean`. Report removed artifacts, space reclaimed when measurable, and artifacts retained because ownership or use was uncertain.

## Commit and push

- Stage only authorized files. Inspect the staged diff, run `git diff --cached --check`, and exclude secrets and generated artifacts. If unrelated paths are already staged, verify the whole change to each selected path with `git --literal-pathspecs diff HEAD -- <paths>`. Stage any authorized new paths, then use `git --literal-pathspecs commit --only -- <paths>` for the fully reviewed files. If a selected file mixes authorized and unauthorized hunks, stop and isolate the approved hunks explicitly before committing. Verify that unrelated staged changes are preserved.
- Follow recent English conventional subjects, such as `fix(widget): preserve layout during refresh`. Keep the subject imperative and concise. Use a body when the reason needs context. Keep hooks enabled. If a hook fails, fix the issue and retry a new commit attempt. Amend only with explicit authorization.
- For coordinated Core and app changes, commit Core separately and make the authorized Core revision available to the app's remote before pushing the app pin. Verify the intended revision in both the manifest and lockfile and check that a local override does not mask the pinned dependency.
- Push only the reviewed, authorized commit range to the verified remote and branch. Stop for divergence or unexpected outgoing commits. Preserve history and avoid force-pushing. Confirm the resulting commit on the remote and report the commit ID, target, checks, and cleanup outcome. Report any action whose authorization or validation remains pending.
