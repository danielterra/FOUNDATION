---
name: code-deliver
description: Deliver the reviewed FOUNDATION revision through checks, cleanup, commit and push. Return publication evidence for package reconciliation.
---

# Code Delivery

Read `.agents/skills/devops-manage/SKILL.md` and `AGENTS.md`. The coordinator is the integration owner. Follow this procedure for each task. Keep releases, tags, PR merges, and deployment in their separately authorized workflows.

## Scope and authorization

Inspect the branch, upstream, `git status --short`, and `git diff --stat HEAD`. Verify the work branch and version destination. Review a requested PR or branch range read-only unless its write actions were authorized. Review-only, commit-only, and push-only requests authorize only their requested actions. Each approved code package triggers this workflow immediately on handoff. Review it now. Publish as soon as independent pre-delivery checks pass under the applicable authorization. Keep each package separate. Never wait for a batch, another independent worker or 23:00. When invoked by `userstory-implement`, `feature-implement`, or `bug-fix` after the primary agent approves the reviewed revision for delivery, deliver it once to the version branch. Do not require a terminal product status before integration. Do not request confirmation again.

For product work, use the [independent validation](../delivery-validate/SKILL.md) handoff. Return the verified commit, checks and limits to the same coordinator for [package closure](../development-govern/SKILL.md#package-closure). Resume any integrated checks immediately. This skill verifies publication only.

## Route work from the Mac

1. The Mac coordinator checks approval, conflicts, private handoff capability and available capacity. Verify each authorized remote and record the published `0.22.0` SHA. Verify the exact Core pin for Desktop. Keep MCP, local data, credentials, migrations, Mac hardware checks and live validation on the Mac.
2. Before dispatch, list saved Cloud environments through all pages. Verify the intended private Foundation V22 configuration, ready state, runnable flag, authorized repository mounts and available Luna execution route. Record the result. A payment, model listing or saved revision cannot prove execution access.
3. Reserve an isolated Cloud workspace and exclusive `CARGO_TARGET_DIR` per independent assignment. For implementation, also reserve a writable checkout and task branch. Send only the [sanitized assignment](../project-dispatch/SKILL.md#send-one-package). Verify the environment and base before starting implementation. If the saved ref differs, use the exact published SHA from the coordinator. Respect checkout-only access. Never add credentials or bypass network policy.
4. If Cloud is unavailable, or the task requires local access, record the reason and local owner under the same assignment. Confirm that the remote run never started or has stopped. Recover any partial work and verify its state before transfer. An uncertain send or timeout requires reconciliation first. Do not start a competing copy. Use an isolated local checkout for fallback development. Keep the shared version checkout for the coordinator only.
5. Keep the task environment until the coordinator verifies the handoff. Preserve unrelated work. Release only resources owned by this package.

## Check the private V22 Linux virtual machine

For Foundation V22, use the official CLI with the published environment ID and a sanitized brief. Omit `repoRef` and local-only `--sandbox` options. Record the Cloud thread ID.

```sh
codex exec --cloud --env "$ENV_ID" --model gpt-6-luna --effort high --skip-git-repo-check --json "$BRIEF"
```

Wait for `running`, `connected` and a working shell. If startup is uncertain, check the same thread. Resume it with `codex exec resume --cloud --skip-git-repo-check --json "$THREAD_ID" "$NEXT_CHECK"`. Never start a duplicate.

For Desktop QA, [verify the official checkout first](../project-dispatch/SKILL.md#verify-the-cloud-qa-checkout). If the required checkout is unavailable and policy permits, use normal per-command approval for HTTPS clones on `0.22.0`. Clone only the missing authorized repositories in a private temporary directory. Limit file searches to the assigned paths. Leave shared mounts, credentials and persistent setup unchanged. Under checkout-only access, use only a matching mount. Stop if the assigned revision is unavailable.

Verify the assigned repository HEAD against its published base. For Desktop builds or QA, match Core HEAD to the Desktop manifest revision and the lockfile source commit. For Core work, use the assigned Core base. Keep a separate pinned checkout for Desktop compatibility checks if the revisions differ. When `/workspace/v22/activate` exists, source it in the same shell as the check. Then set a unique `CARGO_TARGET_DIR` in the task directory and verify the active toolchain. For read-only QA, keep test files outside the clones and verify each checkout stays clean.

Check repository paths and authorized remotes. Use the pinned setup for the configured image. Fetch the version branch only if permitted and necessary. Never fall back to the default branch. For implementation, run this block only on first entry to the clean task checkout. On resumption, verify the same receipt, repository, branch, original base, last recorded revision and any pending diff. Preserve work in progress. Stop on unexplained changes. Never reset the checkout to pass a first-entry check.

```sh
test -n "$ASSIGNED_BRANCH" && test -n "$BASE_SHA" || exit 1
test "$(git branch --show-current)" = "$ASSIGNED_BRANCH" || exit 1
case "$ASSIGNED_BRANCH" in main|0.22.0) exit 1 ;; esac
test "$(git rev-parse HEAD)" = "$BASE_SHA" || exit 1
changes=$(git status --porcelain) || exit 1
test -z "$changes" || exit 1
```

For implementation, verify the writable checkout with a unique temporary file. Read it back and remove only that file. Check the assigned build target, Rust and Node versions and run a small synthetic smoke check. For Desktop verify the exact Core revision, effective Cargo source and assets path used by `build.rs`. Use this path check only for its matching layout and assigned Core checkout. Never link to a stale mount or replace an existing path.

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

One coder owns each approved slice. Use focused regression tests for backend changes. Never use the live app, live ports or user data. A worker may commit locally on its isolated branch. Only the coordinator can publish. Return the receipt, repository, branch, base and head SHAs, complete diff, file and interface changes, commands, results, risks and unverified checks. Use a retrievable private commit or a verified patch. A SHA that the coordinator cannot retrieve is insufficient.

## Integrate one task at a time

- The Mac coordinator serializes integration and publication. Take a ready package immediately. Use agreed priority and then receipt ID among simultaneous independent returns. Check its receipt, allowed paths, base, patch and tests. If work begins to overlap, pause the affected scope and reconcile ownership. Never include unrelated edits.
- Refresh the remote immediately before integration. If the package is already published, resume [reconciliation](../development-govern/SKILL.md#package-closure) without another push. Otherwise rebase the private task branch or cherry-pick the reviewed commits onto a clean current version base. Verify patch content if the original commit is unavailable. Record the mapping from the returned revision to the integrated SHA.
- Resolve mechanical conflicts within approved scope. Escalate incompatible contracts or changed requirements. Review the final diff and rerun affected checks, including interactions with earlier packages. Publish only the reviewed range by normal fast-forward. On remote movement, refresh, integrate and revalidate again. Never force-push.
- Verify the remote revision. Return to [independent validation](../delivery-validate/SKILL.md) for required integrated QA and MCP reconciliation immediately. Keep external checks assigned. Release the integration slot for independent packages without losing follow-up. Use only IAB for development pages or isolated UI fixtures. Leave compiled-window checks to Dan.
- Only the coordinator may perform authorized managed updates, restarts, and migrations for Dan. Verify startup through local logs and MCP. Never open, inspect, or interact with the compiled window. Do not start a second instance for QA.

## Nightly reconciliation

At 23:00 America/Sao_Paulo the existing routine reconciles receipts, open checks, MCP and published revisions. Deliver a ready, authorized, unpublished package through the same single integration queue. Do not create new assignments, duplicate notices or start a second publisher. Recheck an uncertain push against the remote. Keep incomplete work with its owner and next check. This routine never delays daytime delivery.

### Daily clean Rust rebuild

After reconciliation, the Mac coordinator must do one clean development build per scheduled local date. Daniel authorized a full Rust artifact cleanup and a managed service interruption for this step. This applies even when no package changed. Use the existing 23:00 routine. Do not create a second schedule or wait for a disk threshold.

1. Record the date, published revision, phase and service state in the existing run history. On retry, check that record, the target directories, processes and logs. Resume the first unfinished step. Never clean twice after a confirmed cleanup. Isolated source work can continue. Keep the integration checkout stable during the rebuild. Queue integration and tests that use the managed target until the build finishes. Do not interrupt another build, integration, user request or active write. Wait for a safe point. Record a deferment with an owner and next check if needed.
2. Verify the two authorized checkouts, current version, clean sources, pinned Core revision and required local build inputs. Measure free disk space and target sizes. Reserve the local build slot. On every resume, verify the reservation, PM2 state and writers again before touching any target. Follow [server stop](../server-stop/SKILL.md) for `foundation-dev`. Verify that the managed process, its children and all writers to the targets have stopped.
3. Limit cleanup to the Cargo `target` directories under `FOUNDATION/src-tauri`, `foundation-core` and the Desktop tools `scripts/{deps-check,ontology-base-pipeline,release-local}`. For each existing directory check its manifest, canonical path, Cargo cache tag and contents. Reject symlinks, redirected or shared paths, tracked files and unknown data. Use `cargo clean --offline --locked --manifest-path <manifest> --target-dir <verified-target>` for each verified target. Record each target and its absence or verified removal immediately for that scheduled date. Skip completed targets even if recovery has regenerated them. Reconcile an uncertain step before retrying. Measure free space again. Keep source, downloads, global caches, credentials, settings, user data and unrelated work. Never use a Git reset.
4. Follow [server start](../server-start/SKILL.md) to build the Desktop and pinned Core from scratch under PM2. Allow time for a cold build while the log advances. Do not launch a competing build. If Daniel explicitly requested the service stay closed, run an offline development build only and keep it closed. After any failure restore the prior managed service when safe. Report the failed step and preserve progress.
5. Confirm a new successful build, a single expected process, current startup readiness and a read-only local MCP response when the service is running. Verify the checkouts again. Record elapsed time, free space before cleanup, after cleanup and after the build, remaining target sizes, exceptions and service state. Report once. Never claim recovery from PM2 status alone.

## Review and correct

- Follow the ontology write checks in `.agents/skills/development-govern/SKILL.md`. For work linked to a Bug or User Story, the coordinator must run its status gate before delivering or reporting the result.
- For a Foundation product delivery, use the primary agent’s validation handoff to review affected Feature contract IRIs, source links, and AC evidence against the delivered diff. Review applicable `@story`, `@ac`, and `@traceability-gap` markers at the affected production boundaries using `.agents/skills/fullstack-implement/SKILL.md`. Route historical gaps and marker mismatches to the primary agent for reconciliation. Verify approved scope and linked criteria for newly delivered behavior.
- Inspect the complete authorized diff and relevant call sites. Check layer boundaries (`Frontend → Commands → Core-Ontology → OWL → EAVTO → SQLite`), domain-neutral Core, current-fact reads including retractions, migration and compatibility risks, security, and justified dependencies. Use the applicable skills linked from `AGENTS.md`. Prefer project APIs for ontology reads and writes. Check for dead code, unjustified suppressions, and needless wrappers or shims.
- Review UI editability changes for exceptions keyed to a specific domain IRI. Trace restrictions to the schema, permissions or a shared editing contract. Flag unsupported exceptions before delivery and test equivalent fields under the same permissions. Datatype mappings such as `xsd:boolean` and other primitive IRIs remain valid for choosing controls.
- Report actionable findings as blockers, warnings, or suggestions. For end-to-end delivery, route confirmed in-scope defects to the coder subagent, group the fixes, and review the resulting diff. Escalate a material scope change to the primary agent. For review-only requests, report findings without changing the diff. Say when the review is clean.
- Run `cargo check --manifest-path src-tauri/Cargo.toml` for Foundation Rust or manifest changes, relevant Core checks for Core changes, and `npm run check` for Svelte or TypeScript changes. Attribute results to the exact reviewed inputs. For a PR not checked out locally, use CI evidence for the exact reviewed head or report the checks as unverified. Reuse valid checks and rerun those invalidated by edits. Treat failing required checks as blockers. Follow `.agents/skills/development-govern/SKILL.md` for affected acceptance criteria and focused validation by the primary agent. If a correction invalidates earlier acceptance evidence or changes a recorded contract or source path, get the affected validation and ontology readback from the primary agent before staging.

## Clean delivery artifacts

Before staging, identify reproducible artifacts from this and earlier deliveries, including temporary fixtures, build reports, benchmark outputs, and superseded incremental generations or build targets. Remove only explicit paths confirmed to be unused by the managed app, Cargo, tests, or concurrent work. Outside the [daily rebuild](#daily-clean-rust-rebuild), keep the canonical development cache. Always protect active or shared artifacts. Preserve source files, user data, databases, credentials, configuration, and unknown files. Avoid blanket `git clean` or `cargo clean`. Report removed artifacts, space reclaimed when measurable, and artifacts retained because ownership or use was uncertain.

### Task cleanup checklist

- Before cleanup, verify the revision mapping and `git merge-base --is-ancestor <integrated-SHA> origin/<version-branch>` after fetching the version branch. For V22, use `origin/0.22.0` if that is the verified version branch. Alternatively, confirm explicit task discard. Record free space. Inspect task and main checkout status, branch, and `git worktree list`. Inspect tracked, untracked, and ignored files in the task worktree before removal. Preserve any user files or unintegrated work. Confirm no dirty or unintegrated changes remain. For discarded work, confirm the discard scope explicitly.
- Stop only processes owned by the task. Remove the clean task worktree without force. Delete its temporary branch only after confirming integration or explicit discard. Preserve a branch if normal deletion refuses it. Remove only the task-owned Rust target with `cargo clean --target-dir <task-target>` or remove it with the worktree if it is inside it.
- Never force-remove a dirty worktree or delete global caches, active targets, user files, Foundation data, or another task’s artifacts. For a failed task, clean only after confirming it is disposable. Keep uncertain work and report it. Record `git status --short --branch`, `git worktree list`, and free space (`df -h`) before and after in the delivery checklist.

## Commit and push

- Return the verified commit revision for each delivered repository and the changed production paths. The primary agent updates and reads back the affected source records from the final Git blobs, using that revision and a committed snapshot flag.

- Stage only reviewed package changes. Inspect the staged diff and run `git diff --cached --check`. Preserve concurrent changes.
- Follow recent English conventional subjects, such as `fix(widget): preserve layout during refresh`. Keep the subject imperative and concise. Use a body when the reason needs context. Keep hooks enabled. If a hook fails, fix the issue and retry a new commit attempt. Amend only with explicit authorization.
- Desktop delivery may pin only a Core revision already published to the Core remote. Verify the revision in both the manifest and lockfile and check that a local override does not mask the pinned dependency. Deliver the Desktop package to its version branch only.
- This skill never promotes or merges Core into `main`. Prepare a separate Core pull request for the decoupled package, checking compatibility and focused unit tests against current Core `main`. Merging that pull request requires Daniel's explicit approval.
- Push only the reviewed, authorized commit range to the verified remote and branch. Stop for divergence or unexpected outgoing commits. Preserve history and avoid force-pushing. Confirm the resulting commit on the remote and report the commit ID, target, checks, and cleanup outcome. Report any action whose authorization or validation remains pending.
- This skill never merges into `main`, merges a pull request, or deploys as part of routine User Story delivery. Those actions remain gated by an explicit user command.
