---
name: code-deliver
description: Deliver the reviewed FOUNDATION revision through checks, cleanup, commit and push. Return publication evidence for package reconciliation.
---

# Code Delivery

Read `.agents/skills/devops-manage/SKILL.md` and `AGENTS.md`. The coordinator is the integration owner. Follow this procedure for each task. Keep releases, tags, PR merges, and deployment in their separately authorized workflows.

## Scope and authorization

Inspect the branch, upstream, `git status --short`, and `git diff --stat HEAD`. Verify the work branch and version destination. Review a requested PR or branch range read-only unless its write actions were authorized. Review-only, commit-only, and push-only requests authorize only their requested actions. If the user requested delivery after development, continue directly when the work passes its applicable checks and primary-agent validation. When invoked by `userstory-implement`, `feature-implement`, or `bug-fix` after the primary agent approves the reviewed revision for delivery, deliver it once to the version branch. Do not require a terminal product status before integration. Do not request confirmation again.

For product work, use the [independent validation](../delivery-validate/SKILL.md) handoff. Return the verified commit, checks and limits to the same coordinator for [package closure](../development-govern/SKILL.md#package-closure). Resume any integrated checks immediately. This skill verifies publication only.

## Route work from the Mac

Apply the temporary V22 workflow in `AGENTS.md` while it is active. The sole editor works in the current Mac checkout on `0.22.0`. Check the working tree and remote first, stage only task files, and deliver the reviewed commit directly. Skip Cloud dispatch and task branch and worktree procedures. Clean only test artifacts created exclusively for the task.

- The coordinator stays on the Mac. Read and update product records only through the local Foundation MCP. Include the Foundation access rules from `AGENTS.md` in each dispatch. Keep migrations, private data, and hardware-specific checks on the Mac.
- Verify private publication and a successful smoke test before dispatch. Until then, queue new portable tasks. Existing local deliveries may finish. On each fresh virtual machine, activate the pinned setup and verify the baseline revisions, Rust, Node, the native smoke check, and a short synthetic test. Fetch the latest V22 branch and the exact Core revision from the Desktop lockfile before creating the task branch. Do not use the setup baseline as the delivery base.
- Give Luna a separate Cloud virtual machine and task branch for each portable implementation, heavy build, or synthetic test. Send only the minimum technical brief, the verified version revision, synthetic cases, and required checks. Exclude database copies, MCP exports, credentials, user profiles, personal data, and private logs.
- If a Cloud assignment cannot start or its approved worktree is read-only, keep the task queued while the coordinator resolves provisioning. Run new portable implementations and Linux tests only with Luna in a writable Cloud VM. The coordinator continues integration and hardware-specific validation on the Mac for work already delivered.
- Before Luna edits or builds, verify the assigned worktree and branch, read a tracked file, and create, read back, then remove one uniquely named temporary file in that worktree. Verify the task-specific build destination when the assignment needs it. If any check is denied, report the exact failed check and stop that assignment.
- Retrieve the task commit and test evidence through the private handoff. The coordinator verifies the revision and evidence locally, then rebases and integrates one task at a time. If Cloud checks cannot exercise Mac hardware or real data, the coordinator performs the required checks on the Mac. Record the result through the local MCP.
- Keep the task environment until the handoff is verified. Apply the cleanup checklist to the isolated environment and the local integration worktree. Release only resources owned by the completed task.

## Check the private V22 Linux virtual machine

Run this check only in the assigned Linux virtual machine. Run it in the Desktop repository before a build. Compare the fetched `origin/0.22.0` revision with the current SHA from the coordinator. If they differ, report the mismatch and wait for an updated base. Do not use `main`.

```sh
. /workspace/v22/activate || exit 1
git fetch origin 0.22.0 || exit 1
git rev-parse --verify origin/0.22.0 || exit 1
```

After the SHA matches, check the Core path that `build.rs` uses. Stop and report any error. Never replace an existing path.

```sh
core=/workspace/foundation-core
link=/workspace/v22/foundation-core
[ -d "$core/assets" ] || { echo "Missing Core assets" >&2; exit 1; }
if [ ! -e "$link" ] && [ ! -L "$link" ]; then
    python3 -c 'import os, sys; os.symlink(sys.argv[1], sys.argv[2])' "$core" "$link" || exit 1
fi
if [ ! -L "$link" ] || [ ! -d "$link" ] || [ ! "$link" -ef "$core" ]; then
    echo "Unexpected Core path at $link" >&2
    exit 1
fi
```

## Delivery scope

The coordinator creates a clean worktree and temporary branch per task from the current V22 (0.22.0) version branch. Give each task a named, exclusive `CARGO_TARGET_DIR` outside the shared checkout and shared targets. Luna works only in that worktree. Parallelize independent tasks within available RAM and CPU. Luna must not use the main checkout, real app, real database or ports, publish, or run Code Delivery. For backend work, use test-driven development with focused unit or regression tests; do not start the real app. Luna may commit locally and must return the branch, SHA, changed paths, checks, and limits to the coordinator. Review and deliver only that package to the version branch. Preserve unrelated WIP and unpublished commits. Verify the outgoing range before pushing; stop if it contains unreviewed changes. Never force-push. Bug packages require focused unit tests; reuse valid evidence and complete all outstanding independent checks.

## Integrate one task at a time

- The coordinator checks scope, task evidence, and uncommitted or unintegrated work. Update the version base from the verified remote. Rebase the task branch in its worktree onto the current version branch. Resolve conflicts without discarding user work; stop for a material conflict.
- Revalidate checks affected by the rebase. Use only the in-app browser (IAB) for UI checks on a development page or isolated fixture. Leave compiled-window checks in QA for Dan. Record the exact approved SHA.
- Deliver only that SHA to the version branch by fast-forward or an appropriate merge. Never force-push the version branch. Verify the remote result and return the main checkout to a clean version branch without overwriting existing work. If it is dirty, preserve the work and report the blocker.
- Only the coordinator may perform authorized managed updates, restarts, and migrations for Dan. Verify startup through local logs and MCP. Never open, inspect, or interact with the compiled window. Do not start a second instance for QA.

## Review and correct

- Follow the ontology write checks in `.agents/skills/development-govern/SKILL.md`. For work linked to a Bug or User Story, the coordinator must run its status gate before delivering or reporting the result.
- For a Foundation product delivery, use the primary agent’s validation handoff to review affected Feature contract IRIs, source links, and AC evidence against the delivered diff. Review applicable `@story`, `@ac`, and `@traceability-gap` markers at the affected production boundaries using `.agents/skills/fullstack-implement/SKILL.md`. Route historical gaps and marker mismatches to the primary agent for reconciliation. Verify approved scope and linked criteria for newly delivered behavior.
- Inspect the complete authorized diff and relevant call sites. Check layer boundaries (`Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`), domain-neutral Core, current-fact reads including retractions, migration and compatibility risks, security, and justified dependencies. Use the applicable skills linked from `AGENTS.md`. Prefer project APIs for ontology reads and writes. Check for dead code, unjustified suppressions, and needless wrappers or shims.
- Review UI editability changes for exceptions keyed to a specific domain IRI. Trace restrictions to the schema, permissions or a shared editing contract. Flag unsupported exceptions before delivery and test equivalent fields under the same permissions. Datatype mappings such as `xsd:boolean` and other primitive IRIs remain valid for choosing controls.
- Report actionable findings as blockers, warnings, or suggestions. For end-to-end delivery, route confirmed in-scope defects to the coder subagent, group the fixes, and review the resulting diff. Escalate a material scope change to the primary agent. For review-only requests, report findings without changing the diff. Say when the review is clean.
- Run `cargo check --manifest-path src-tauri/Cargo.toml` for Foundation Rust or manifest changes, relevant Core checks for Core changes, and `npm run check` for Svelte or TypeScript changes. Attribute results to the exact reviewed inputs. For a PR not checked out locally, use CI evidence for the exact reviewed head or report the checks as unverified. Reuse valid checks and rerun those invalidated by edits. Treat failing required checks as blockers. Follow `.agents/skills/development-govern/SKILL.md` for affected acceptance criteria and focused validation by the primary agent. If a correction invalidates earlier acceptance evidence or changes a recorded contract or source path, get the affected validation and ontology readback from the primary agent before staging.

## Clean delivery artifacts

Before staging, identify reproducible artifacts from this and earlier deliveries, including temporary fixtures, build reports, benchmark outputs, and superseded incremental generations or build targets. Remove only explicit paths confirmed to be unused by the managed app, Cargo, tests, or concurrent work. Keep the canonical development cache and any shared or active artifacts. Preserve source files, user data, databases, credentials, configuration, and unknown files. Avoid blanket `git clean` or `cargo clean`. Report removed artifacts, space reclaimed when measurable, and artifacts retained because ownership or use was uncertain.

### Task cleanup checklist

- Before cleanup, verify `git merge-base --is-ancestor <approved-SHA> origin/<version-branch>` after fetching the version branch. For V22, use `origin/0.22.0` if that is the verified version branch. Alternatively, confirm explicit task discard. Record free space. Inspect task and main checkout status, branch, and `git worktree list`. Inspect tracked, untracked, and ignored files in the task worktree before removal. Preserve any user files or unintegrated work. Confirm no dirty or unintegrated changes remain. For discarded work, confirm the discard scope explicitly.
- Stop only processes owned by the task. Remove the clean task worktree without force. Delete its temporary branch only after confirming integration or explicit discard. Remove only the task-owned Rust target with `cargo clean --target-dir <task-target>` or remove it with the worktree if it is inside it.
- Never force-remove a dirty worktree or delete global caches, active targets, user files, Foundation data, or another task’s artifacts. For a failed task, clean only after confirming it is disposable. Keep uncertain work and report it. Record `git status --short --branch`, `git worktree list`, and free space (`df -h`) before and after in the delivery checklist.

## Commit and push

- Return the verified commit revision for each delivered repository and the changed production paths. The primary agent updates and reads back the affected source records from the final Git blobs, using that revision and a committed snapshot flag.

- Stage only reviewed package changes. Inspect the staged diff and run `git diff --cached --check`. Preserve concurrent changes.
- Follow recent English conventional subjects, such as `fix(widget): preserve layout during refresh`. Keep the subject imperative and concise. Use a body when the reason needs context. Keep hooks enabled. If a hook fails, fix the issue and retry a new commit attempt. Amend only with explicit authorization.
- Desktop delivery may pin only a Core revision already published to the Core remote. Verify the revision in both the manifest and lockfile and check that a local override does not mask the pinned dependency. Deliver the Desktop package to its version branch only.
- This skill never promotes or merges Core into `main`. Prepare a separate Core pull request for the decoupled package, checking compatibility and focused unit tests against current Core `main`. Merging that pull request requires Daniel's explicit approval.
- Push only the reviewed, authorized commit range to the verified remote and branch. Stop for divergence or unexpected outgoing commits. Preserve history and avoid force-pushing. Confirm the resulting commit on the remote and report the commit ID, target, checks, and cleanup outcome. Report any action whose authorization or validation remains pending.
- This skill never merges into `main`, merges a pull request, or deploys as part of routine User Story delivery. Those actions remain gated by an explicit user command.
