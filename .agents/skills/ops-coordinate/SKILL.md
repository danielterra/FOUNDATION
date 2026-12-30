---
name: ops-coordinate
description: "Route Foundation Objective, Problem and Solution work. Check decisions, metrics, project scope and evidence before a handoff or a status change."
---

# Coordinate Objectives, Problems and Solutions (OPS)

Use [development governance](../development-govern/SKILL.md) for permissions, work classification and status ownership. Use the full Internationalized Resource Identifier (IRI) for each record. Resolve each short class, property and status name in the `foundation:` namespace unless a different prefix is shown. Use the local Foundation Model Context Protocol (MCP).

## Select the next step

Route a reported regression or failure of expected behavior directly to [Bug Fix](../bug-fix/SKILL.md#intake-on-the-mac). Use its release and AC checks without opening an OPS cycle. Use the following path for new needs or changes to the expected outcome.

Start at the first missing prerequisite for the requested work. Use the links below only as needed. A handoff gives the next role the evidence to review. It cannot authorize a new scope or side effect.

| Input or question | Skill | Required result |
| --- | --- | --- |
| Whose need is this? | [Define the objective](../objective-define/SKILL.md) | Owner, measurable outcome and Objective |
| What is wrong? | [Investigate the problem](../problem-investigate/SKILL.md) | Evidence, baseline, target and Daniel's diagnosis decision |
| What could solve it? | [Propose a solution](../problem-solve/SKILL.md) | Separate decision on one version of the Solution |
| Which product receives the change? | [Incorporate the solution](../solution-incorporate/SKILL.md) | Product and Feature scope |
| Which work is necessary? | [Plan the solution](../solution-plan/SKILL.md) | Stories or refactoring with testable criteria |
| What belongs to this Project? | [Check project scope](../project-scope/SKILL.md) | Verified links and exceptions |
| What should come first? | [Prioritize](../project-prioritize/SKILL.md) | Feasible order and proof of what was saved |
| Who can start? | [Dispatch](../project-dispatch/SKILL.md) | One eligible package and one accountable owner |
| Does the change meet its criteria? | [Validate delivery](../delivery-validate/SKILL.md) | Independent results and the applicable [Code Delivery](../code-deliver/SKILL.md) handoff |
| Did the change resolve the problem? | [Verify the solution](../solution-verify/SKILL.md) | Delivered revision and comparable observations |
| Did the owner reach the objective? | [Review the objective](../objective-review/SKILL.md) | Outcome decision based on evidence |

## Common contract

- Read the live class, inherited and instance rules, allowed statuses, required fields, property domains and ranges. Match scope, identity and evidence before creating records. Preserve prior decisions, measurements and links. Remove private data from examples and handoffs.
- Check coverage at each level before you create a record or report a missing item. Follow all relevant search pages and property cursors, including nested links. Compare distinct identifiers with the expected set when available. If you only need a total, use a verified exact count. Report gaps in your evidence separately from gaps in the work under review.
- Use the current class IRI and exact status IRI from MCP. Record the change and dated evidence together. Read back status, links and evidence. After a timeout, read before retry. Skip a completed transition. Stop on a newer conflicting decision.
- Ask Daniel for one decision at a time. Identify the record, revision, scope, actor, time and decision source. Reuse an explicit decision for unchanged scope. A suggestion, a board entry or a schedule cannot grant approval.
- For every Problem, apply the [measurement contract](references/problem-metrics.md) before confirming the diagnosis, dispatching its remedy or verifying the outcome. Keep evidence for each affected Problem separate.
- A missing contract stops the affected transition. Preserve the current valid state. Report the gap through [ontology modeling](../ontology-model/SKILL.md). Do not change schema or bulk-update legacy records.
- Use `Blocked` only where allowed, after reversible options fail on an external dependency. Identify the owner, required action and condition to resume. Queue time and pending review do not qualify.
- At handoff give the next role the verified IRIs, current states, decision references, evidence, limits and next permitted action. Preserve unrelated work.
- Keep the local coordinator responsible for each independent package from dispatch through [package closure](../development-govern/SKILL.md#package-closure). A receipt confirms assignment only. A developer handoff starts independent review immediately. Track each receipt separately. Parallel development does not merge scopes or authorize concurrent publication.
