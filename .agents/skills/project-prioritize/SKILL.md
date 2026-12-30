---
name: project-prioritize
description: "Order a verified Foundation Project scope by impact, dependencies, effort and cost. Check whether the ontology can store that order."
---

# Prioritize project work

**Input** — The verified [project scope](../project-scope/SKILL.md), the owner's priorities, applicable metrics or Bug evidence and current dependencies. Apply the [shared rules](../ops-coordinate/SKILL.md#common-contract).

1. Exclude delivered, rejected, cancelled, duplicate and out-of-scope items. Identify active work separately. Resolve `dependsOn` links and delivery prerequisites. Report cycles and missing dependencies. Never present a dependent item as ready before its prerequisites.
2. Compare expected user value, measured impact, risk and urgency. Estimate effort, elapsed time and cost with units, assumptions and uncertainty. Mark unknowns. Honor Daniel's explicit order where feasible. Otherwise order eligible items by value and impact, then cost and effort. Keep an approved tie order or use the IRI for a stable tie.
3. Check the live ordering contract by class and Project. Distinguish an agreed order from a recommendation. Persist only authorized priorities. For Bugs use `bugQueueProject` and a unique four-digit `bugQueueRank` per Project. Lower ranks come first. Leave gaps when possible. Read all ranks, including hidden pages. Check for collisions before writing. Preserve other ranks.
4. For mixed work, check for a typed project membership with an item reference and sortable position. A Bug rank, a Task priority and a display order have different scopes. If the contract is absent, report the order as unsaved. Route the gap to [ontology modeling](../ontology-model/SKILL.md). Never simulate a queue with labels, comments or invented Tasks.

5. Identify independent packages. Compare the dependency graph, file sets, generated outputs, interfaces, schema changes and required test resources with active assignments. Serialize packages with any shared write path, shared interface, dependency or uncertain boundary. Keep one delivery set intact. A Core change must reach the authorized remote before its dependent Desktop pin. Record which predecessor and check release each hold.

**Output and handoff** — Read back saved order and membership. Report ties, estimates, dependencies, conflicts and unsaved positions. Keep statuses unchanged. Give [dispatch](../project-dispatch/SKILL.md) the approved eligible packages and their exclusive scopes. Apply priority among ready items. A slow independent package must not delay delivery of a ready item. An explicit assignment can proceed without a stored mixed queue.
