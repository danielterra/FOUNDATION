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
3. If the managed app is stopped or errored, use `$server-start`. If it is online and logs show the MCP listener is active, do not restart it; wait 60–180 seconds and retry MCP tool discovery/call once.
4. If Foundation has just closed and reopened, or Codex still reports a handshake failure while Foundation is healthy, restart the **Codex MCP connection** from Codex desktop: **Settings → MCP Servers → Foundation → Restart**. This is distinct from restarting the Foundation app. The Codex docs also expose `/mcp` in the composer to inspect connected servers.
5. If logs show a failed MCP bind or the app cannot serve MCP, use `$server-restart` after reviewing the logs and process state. Do not restart a healthy app just because the Codex-side MCP handshake failed.
6. Confirm recovery by discovering Foundation MCP tools and making a harmless read-only call. Only then resume ontology reads or writes.

## Stop condition

If the app is healthy but Codex still cannot complete the MCP handshake after restarting the Foundation entry in Codex Settings, treat it as a Codex MCP-client/session failure. Do not use raw HTTP, SQLite, or the Foundation chat to bypass it, and do not claim MCP is restored. Report the evidence and ask the user to restart the Codex app/session only as a last resort; retry MCP discovery after that refresh. Keep the current task state intact.

## Safety

- Never ask the user to reconnect WhatsApp to repair Foundation MCP.
- Never kill processes manually or run an unmanaged development server; use `server-start`, `server-stop`, or `server-restart`.
- Do not perform ontology mutations until a real Foundation MCP tool call is available.
- Preserve the current release branch and all existing working-tree changes.
