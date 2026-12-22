---
name: foundation-mcp-reconnect
description: Restore Foundation MCP availability when tools are missing or the Codex MCP connection fails. Diagnose the managed app before restarting it.
---

# Reconnect Foundation MCP

Use this when Foundation MCP tools are unavailable in the current Codex session. Read `.agents/skills/devops-manage/SKILL.md` first and follow the managed server skills.

## Recovery

1. Check whether Foundation MCP tools are registered in the current Codex session. Do not use the Foundation chat as a substitute for MCP.
2. Inspect `foundation-dev` through PM2 and read recent application logs with `npm run logs -- <lines>`. Check for `[STARTUP] executor_ready`, `MCP server listening`, and MCP bind or initialization errors.
   Backend changes trigger a Tauri rebuild that can temporarily interrupt MCP: wait 1–3 minutes from the start of the rebuild before retrying; avoid frequent polling and do not restart a healthy app for this expected interruption.
3. For connectivity diagnosis, compare the Codex MCP call with a direct HTTP health check to the app's loopback MCP endpoint. Discover the endpoint and port from the current source or startup log; do not assume a port. POST MCP `initialize` and `tools/list` with short timeouts and report the HTTP status plus server name/version and tool count. Also make at most one bounded, harmless, read-only `tools/call` (for example, describe a non-user-specific class) to check handler execution. Keep every request on `127.0.0.1`/`localhost`. These are diagnostics only: never use HTTP `tools/call` as an alternate path to complete ontology reads or writes, and never use this check to bypass the Codex MCP connection.
   - If `initialize`/`tools/list` succeed but the read-only call hangs or errors, the listener is up but Foundation tool execution is unhealthy; check app logs/executor state.
   - If loopback HTTP health and a read-only call succeed while the Codex MCP call fails, Foundation's MCP listener and tool execution are serving requests; diagnose the Codex MCP client/connection and do not restart a healthy Foundation app.
   - If loopback HTTP fails, check listener/bind/init logs and PM2 health before deciding whether the managed app needs recovery.
4. If the managed app is stopped or errored, use `$server-start`. If it is online and logs show the MCP listener is active, do not restart it; wait 60–180 seconds and retry MCP tool discovery/call once.
5. If Foundation has just closed and reopened, or Codex still reports a handshake failure while the HTTP health check succeeds, restart the **Codex MCP connection** from Codex desktop: **Settings → MCP Servers → Foundation → Restart**. This is distinct from restarting the Foundation app. The Codex docs also expose `/mcp` in the composer to inspect connected servers.
6. If logs show a failed MCP bind or the app cannot serve MCP, use `$server-restart` after reviewing the logs and process state. Do not restart a healthy app just because the Codex-side MCP handshake failed.
7. Confirm recovery by discovering Foundation MCP tools and making a harmless read-only MCP call through Codex. Only then resume ontology reads or writes.

## Stop condition

If the app is healthy and loopback HTTP health checks plus the read-only tool call succeed but Codex still cannot complete the MCP handshake after restarting the Foundation entry in Codex Settings, treat it as a Codex MCP-client/session failure. Do not use HTTP `tools/call` to complete the blocked product operation, SQLite, or the Foundation chat as a bypass, and do not claim the Codex MCP connection is restored. Report the evidence and ask the user to restart the Codex app/session only as a last resort; retry MCP discovery after that refresh. Keep the current task state intact.

## Safety

- Never ask the user to reconnect WhatsApp to repair Foundation MCP.
- Never kill processes manually or run an unmanaged development server; use `server-start`, `server-stop`, or `server-restart`.
- Do not perform ontology mutations until a real Foundation MCP tool call is available.
- Preserve the current release branch and all existing working-tree changes.
