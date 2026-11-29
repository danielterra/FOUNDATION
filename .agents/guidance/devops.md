# DevOps and Runtime Guidance

Read before managing the local app, logs, branch/release delivery, or CI configuration. The orchestrator must include this guide in DevOps briefs.

## Managed development server
- ALWAYS when a task needs browser UI inspection, use Codex's integrated browser in the background at 1440×900 (laptop/MacBook reference); bring it forward only if the user asks to watch. Never use Safari or another standalone browser.
- ALWAYS let Codex manage `foundation-dev` through PM2 and `.agents/skills/server-start`, `server-stop`, or `server-restart`; NEVER launch `npm run tauri dev` directly or run `pm2 restart`.
- ALWAYS inspect recent logs and process state before restarting; restart only when evidence shows the server is failed, stuck, or unable to serve local app/MCP work.
- ALWAYS kill processes only through managed skills and targeted orphan cleanup of `FOUNDATION.exe`; NEVER kill unrelated node or cargo processes.
- ALWAYS read logs with `npm run logs [N]` or `pm2 logs foundation-dev --lines N --nostream`; investigate in order: logs → message history → DB → code.
- ALWAYS rotate application logs daily and retain no more than the latest three days of timestamped entries; clean up at startup and while the app remains open.
- ALWAYS check process health when Foundation MCP is unavailable; if down, use `server-start`, and if running, wait 60–180 seconds before retrying a transient drop. NEVER fall back to curl/SQLite or ask the user to reconnect; return missing ontology operations to a MCP-capable agent.
- ALWAYS use the managed cache-clean restart for a Vite SSR zombie or stalled startup evidenced by `vite:invoke fetchModule` timeouts or missing `[STARTUP]`/`[FRONTEND]` logs.
- ALWAYS rely on automatic rebuild after Rust source changes; restart only when required by the observed failure.
- ALWAYS start the desktop app maximized to the available display bounds.

## Release and delivery
- ALWAYS keep CI/release builds on the configured explicit tag or manual workflow trigger; NEVER add branch-merge deployment triggers without explicit user request.
- ALWAYS keep the dev bridge bound to loopback and the exact development origin with `.serve_assets(false)`; NEVER expose it or its asset-serving endpoint in release builds.
- NEVER run `npm run build`; production builds use the release flow. NEVER edit `ontology.sql` manually; mutate the live ontology through MCP and capture the dump in release flow.
- ALWAYS continue on branch `0.22.0` until the user publishes it; NEVER create a different release branch before explicit user confirmation.
- ALWAYS use `$release-create` for releases and keep deployment intentional.
- NEVER leave dead code, unreachable dispatch entries, orphan components, or files after a fix.
- ALWAYS name work artifacts `YYYYMMDD-HHMMSS-description.md`.
