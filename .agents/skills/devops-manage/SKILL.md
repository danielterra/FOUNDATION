---
name: devops-manage
description: "Manage Foundation local server lifecycle, logs, authorized Git delivery, CI, releases, and deployment."
---

# Delivery and Runtime Operations Skill

Use before managing the local app, logs, branch/release delivery, or CI configuration.

For product changes, follow `.agents/skills/development-govern/SKILL.md` for Feature/User Story/AC status ownership and validation readback. Build, server, Git, and release state do not establish product completion.

## Managed development server
- Outside the [daily clean Rust rebuild](../code-deliver/SKILL.md#daily-clean-rust-rebuild), choose the shortest practical path that preserves required checks for this local, single-user app. Reuse existing builds and test binaries when they still apply. Present the fastest viable option first when offering choices.
- Use the task worktree and integration procedure in `.agents/skills/code-deliver/SKILL.md`. Preserve source, user data, and concurrent changes.
- The local engineering coordinator manages builds for each active delivery. Use exclusive task Rust targets and limit concurrency by RAM and CPU. Batch edits before compilation, inspect the managed rebuild and active Cargo jobs, then sequence the necessary build and tests to avoid lock contention and redundant recompilation. Let independent, non-conflicting work proceed; rerun checks only when relevant changes invalidate their evidence. Record real failures and preserve required validation.
- For visual Acceptance Criteria, the coder supplies reproducible steps. The coordinator uses only the in-app browser (IAB) for UI checks in development or an isolated fixture. Follow `AGENTS.md`.
- ALWAYS let Codex manage `foundation-dev` through PM2 and `.agents/skills/server-start`, `server-stop`, or `server-restart`; NEVER launch `npm run tauri dev` directly or run `pm2 restart`.
- ALWAYS inspect recent logs and process state before restarting. The scheduled clean rebuild authorizes one managed stop and start. Otherwise restart only when evidence shows the server is failed, stuck, or unable to serve local app/MCP work.
- ALWAYS kill processes only through managed skills and targeted orphan cleanup of `FOUNDATION.exe`; NEVER kill unrelated node or cargo processes.
- ALWAYS read logs with `npm run logs [N]` or `pm2 logs foundation-dev --lines N --nostream`; investigate in order: logs → message history → DB → code.
- ALWAYS rotate application logs daily and retain no more than the latest three days of timestamped entries; clean up at startup and while the app remains open.
- ALWAYS check process health when Foundation MCP is unavailable. During scheduled maintenance only its coordinator may restore the service. Honor an explicit request to keep it closed. Otherwise use `server-start` when down. If running, wait 60–180 seconds before retrying a transient drop. For connectivity diagnosis only, the approved `foundation-mcp-reconnect` workflow may POST `initialize`, `tools/list`, and at most one bounded harmless read-only `tools/call` to the discovered loopback HTTP endpoint. NEVER use HTTP `tools/call`, SQLite, or another route to complete ontology operations as a fallback; return missing ontology operations to a MCP-capable agent.
- ALWAYS use the managed cache-clean restart for a Vite SSR zombie or stalled startup evidenced by `vite:invoke fetchModule` timeouts or missing `[STARTUP]`/`[FRONTEND]` logs.
- For ordinary Rust changes, rely on automatic rebuild. Restart only for an observed failure or the authorized nightly rebuild.
- Rust changes can restart the Tauri backend and interrupt Foundation MCP.
- Inspect the logs. Wait 1–3 minutes from rebuild start before retrying MCP.
- Avoid frequent polling. Do not restart a healthy app for this expected interruption.
- Only Dan may use the compiled window. After an authorized managed update or restart, check logs and local MCP without opening, inspecting, or changing the window.

## Release and delivery

- Desktop may pin only a Core revision already published to the Core remote. Verify the manifest, lockfile, and resolved dependency without local overrides; deliver Desktop to its version branch.
- Promote Core separately through a Core pull request containing only the decoupled package. Verify compatibility and focused unit tests against current Core `main`. Merging the Core pull request requires Daniel's explicit approval.
- ALWAYS keep CI/release builds on the configured explicit tag or manual workflow trigger; NEVER add branch-merge deployment triggers without explicit user request.
- ALWAYS keep the dev bridge bound to loopback and the exact development origin with `.serve_assets(false)`; NEVER expose it or its asset-serving endpoint in release builds.
- NEVER run `npm run build`; production builds use the release flow. Use Foundation MCP to inspect or change the live ontology. Generate Core's `assets/ontology.sql` from tracked Turtle with `export-sql`, then run `verify` against the reviewed allowlist using the [ontology base pipeline](../../../scripts/ontology-base-pipeline/README.md).
- Keep the version branch as the delivery destination. NEVER create a different release branch before that confirmation.
- ALWAYS use `$release-create` for releases and keep deployment intentional.
- NEVER leave dead code, unreachable dispatch entries, orphan components, or files after a fix.
- ALWAYS name work artifacts `YYYYMMDD-HHMMSS-description.md`.
