---
name: feature-code-sync
description: "Reconcile implemented Foundation behavior and production source changes with the structured Feature plan and product graph."
---

# Sync Software Feature with Code

Use the product owner, product workflow, and ontology modeling guides. The primary agent owns ontology writes and final product decisions. Use the current repository and revision for each input. For a recent-commit audit, use the last verified revision and the requested commit endpoint in each repository.

1. Resolve affected Features from the request and changed behavior via Foundation MCP. Read the Feature, complete current story/AC scope, approvals, source records, and typed UX/architecture records. Follow pagination. Preserve concurrent graph edits.
2. Inspect each production file changed by the selected commits. Include the production changes to vendored dependencies and runtime/build inputs. Exclude test-only code and unchanged upstream files. In a commit audit, compute file hashes from the selected Git blobs so uncommitted changes stay outside the audited snapshot. Apply the worktree flag only if the declared scope includes working-tree contents.
3. Reconcile `SoftwareSourceFile` individuals by repository and relative path. Update the observed revision and digest on the existing record. Carry verified renames forward with the existing IRI where applicable. For a verified deletion, record the retired path and revision in the relevant changelog. Use the live schema's removal lifecycle if one is available. Report an inventory lifecycle gap if an obsolete record would still look implemented. Link source files to the supporting Feature and story where the code establishes the relationship. Shared tooling may have no product story.
4. Compare source and behavior with the Feature's structured plan. Reuse existing design IRIs and reconcile affected types, fields, methods, and named inputs. Record their approved or observed status using the live schema. Preserve approved intent and document drift in the applicable changelog.
5. Compare implemented product behavior with each affected acceptance contract. Create missing platform product records when the capability has no owner in the graph. Link individual ACs to their story. Record observable expected behavior and grounded outcomes. An implementation or passing build does not establish validation. Use independent focused checks and link evidence to the AC. Mark delivery drift as `Mudança Pendente` where justified and preserve the existing acceptance contract when a behavior fails it.
6. Read back affected graph records and run `$product-integrity-audit` for the changed slice. Report the audited revisions, production paths, changed product and architecture records, observed validation results, and gaps. Leave implementation and scope approval to their own workflows.

Keep code changes, planning, and release delivery outside this skill. Respond in Portuguese and write technical documentation in English.
