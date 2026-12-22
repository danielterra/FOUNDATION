---
name: feature-remove
description: "Permanently retract an explicitly identified Foundation Feature and its approved dependent product records."
---

# Remove Software Feature

Before cancellation and after the decision is recorded, apply the mandatory state consistency check in `.agents/skills/product-govern/SKILL.md` to the Feature and all linked stories/ACs. A Feature cancellation does not silently cancel child records or prove code removal.

Read the product workflow and ontology modeling guides. This workflow retracts graph records. Use the Feature status to cancel work while retaining its current records. Use the corresponding implementation workflow when the request removes product behavior from code.

Follow `.agents/skills/product-govern/SKILL.md` for Feature status ownership and readback. A cancellation status records a product decision; it does not imply that implementation removal has been completed or validated.

1. Resolve the Feature via Foundation MCP from the request. Read all current stories, ACs, and incoming relationships with pagination. Inspect the linked UX and architecture records, members and inputs, source files, and technical bindings. Resolve each shared record's other consumers before deciding its disposition.
2. Present the exact records proposed for retraction, records that remain because other Features use them, and links requiring repair. Obtain explicit confirmation for the destructive scope. Keep recorded decisions and source inventory history where applicable.
3. Retract only approved records in dependency order. Preserve shared source, UX, architecture, and runtime records. Stop on an unexpected dependency or a failed retraction instead of expanding the deletion.
4. Read back the result and report the Feature IRI, retracted records, and outstanding dependencies. Route authorized source changes through the corresponding implementation and delivery workflow.

Respond in Portuguese and keep technical documentation in English.
