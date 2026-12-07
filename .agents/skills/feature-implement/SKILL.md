---
name: feature-implement
description: "Use when the user asks to implement / develop a Foundation SoftwareFeature whose UserStories are already planned — assigns the approved set once to one full-stack developer, then the primary agent validates and runs $code-deliver. Skill name follows entity-action convention."
---

# Implement Software Feature

Include `.agents/guidance/product-workflow.md` in feature status work. Use the validation and delivery rules in `$userstory-implement`. Do not call that skill once per story.

This skill implements an already planned `foundation:SoftwareFeature` by assigning the approved story set once.

```
Planejado / Pronto para Dev → Em Progresso → one developer stitches the set → primary agent validates → $code-deliver
                                                     (↘ Mudança Pendente / Bloqueado / Rejeitado)
```

Planning skills do not dispatch the developer. This skill performs that single dispatch.

---

## Pré-requisitos

A skill recebe a IRI da SoftwareFeature como argumento (ex. `foundation:SoftwareFeature_1777574442863`).
Se o usuário não informar, peça antes de prosseguir.

## Gate obrigatório — alinhar pedido, Feature, US e ACs

Before changing status or starting implementation, resolve the Feature or User Story in Foundation MCP using the product workflow guide. Verify the request against the complete set of linked stories and criteria, their relationships, statuses, and plans. The primary agent resolves any product scope gap as PO and reads back the records before the architect plans and dispatches each story through `$userstory-implement`. New or changed criteria stay Pending until the primary agent records validation evidence.

Foundation and Foundation-Core development follows this chain: PO (primary agent) → Architect and UX during planning when applicable → one `developer-fullstack` → primary-agent validation → `$code-deliver`. The developer stitches the assigned requirements. Do not send a routine delivery back to the architect. The quick fix in `$userstory-implement` is the only exception, and it requires a defect already covered by an approved AC and plan. Configured applications stay outside this Feature/User Story flow: change that application's ontology, automation, or widget directly.

---

## Instruções

### Passo 1 — Validar estado e carregar US filhas

Em paralelo:

1. `describe_individual([<FeatureIRI>])` — confirme `hasStatus`, `solvesProblem`, `successCriteria`.
2. `search(class_iri: "foundation:UserStory", filters: [{detail: "foundation:partOfFeature", value: "<FeatureIRI>"}], limit: 100)` — lista US filhas com `id` e `status`.

Valide:

- O `hasStatus` da Feature deve ser `foundation:Status_1772596341042` (Planejado) ou `foundation:Status_1773079329634` (Pronto para Dev). Em qualquer outro status, **pare** e avise — replanejar via `$feature-plan` se for "Mudança Pendente".
- Identifique e registre quais US fazem parte do escopo que está sendo entregue. Não trate toda US vinculada como escopo ativo sem confirmar sua relação com `successCriteria`.
- Devem existir US filhas em status `Planejado` ou `Pronto para Dev` (US implementáveis). Se nenhuma existir, **pare** — provavelmente a Feature precisa de `$feature-plan` antes.
- Cada US a ser implementada DEVE ter `implementationPlan` preenchido. Se alguma não tiver, **pare** e peça `$userstory-plan` para ela.

### Passo 2 — Mover Feature para Em Progresso

Antes de tocar código, mova o status:

```
replace_property_values(operations: [
  {
    iri: "<FeatureIRI>",
    property_iri: "foundation:hasStatus",
    values: ["foundation:InProgress"]
  }
])
```

Isso sinaliza no kanban que a Feature inteira entrou em execução e impede que outro fluxo concorrente tente replanejar.

### Passo 3 — Implement the approved set once

Dispatch one `developer-fullstack` with every in-scope story in `foundation:Status_1772596341042` (Planejado) or `foundation:Status_1773079329634` (Pronto para Dev). The developer implements those requirements together, stitches them into one handoff, updates each assigned AC, and returns one report to the primary agent. Do not call `$userstory-implement` per story, and do not send the handoff back to the architect.

Stories already `InProgress` or `Completed` stay out of this dispatch.

If the developer cannot complete the set, stop. Restore the Feature to its previous status (`Planejado` or `Pronto para Dev`) with `replace_property_values`, and report which story blocked the set. Do not start a second developer for the remainder.

### Passo 4 — Validate once, then deliver the whole worktree

The primary agent validates each in-scope story with the `$userstory-implement` validation standard and sets the final story and AC statuses. Use `Completed` only when the in-scope ACs are verified.

Immediately after every in-scope story is Completed, invoke `$code-deliver` once. The standing authorization and whole-worktree scope are the same as in `$userstory-implement`. Do not ask for another delivery confirmation. Do not narrow the commit to the latest story. Confirm the Feature's delivery scope before setting the Feature to Completed.

### Passo 5 — Atualizar changelog da Feature

Use `add_property_values` (não substitua) em `foundation:changelog`:

```
<YYYY-MM-DD> — Feature entregue para teste. <N> User Stories implementadas: <lista de IRIs>. Commit: <hash se já houver, senão "pendente de commit">.
```

A data é a de hoje (resolva via `Today's date` do contexto).

### Passo 6 — Reportar

Mostre ao usuário, em até 10 linhas:

- IRI e label da Feature.
- Status anterior → `Em Progresso`, then the validation and `$code-deliver` result.
- Quantas US foram implementadas, quantas ignoradas e por quê.
- Lista das US entregues (IRI + label) com link para validação.
- The primary agent validates each in-scope story and is the only role that sets it to `foundation:Completed`. Record the scope check and validation results in the Feature changelog. `$code-deliver` then runs once for the whole working tree.

---

## Regras

- **NEVER** implement a Feature that tracks an application configured on Foundation; verify that every in-scope UserStory changes reusable Foundation behavior before starting implementation.
- **ALWAYS** direct application-only behavior to that application's ontology, automations, or widget specs without creating Foundation work items.
- **NEVER** invent status IRIs — use `foundation:InProgress` for Em Progresso.
- **NEVER** continue with a second developer if the set cannot be completed — stop and report so the user can decide.
- **NEVER** move the Feature to `Concluído` from implementation alone. The primary agent confirms delivery scope after validating every in-scope story.
- **NEVER** move a Feature to `Concluído` while any in-scope story lacks primary-agent validation.
- **NEVER** run `npm run tauri dev` or `npm run build` outside the managed server and release flows. The developer runs `cargo check` or `cargo build` and `npm run check` as required by the technical guides.
- **ALWAYS** enter `Em Progresso` before code changes. Dispatch the approved set once to one developer.
- **NEVER** call `$userstory-implement` once per story from this skill. Follow its validation and `$code-deliver` rules for the set.
- **ALWAYS** use `add_property_values` para o `changelog` — é histórico cumulativo.
- **ALWAYS** responda ao usuário em português (AGENTS.md).

## When NOT to use this skill

- Implementar uma única US → `$userstory-implement`
- Planejar a Feature antes de implementar → `$feature-plan`
- Sincronizar US com o código existente → `$feature-code-sync`
- Remover Feature → `$feature-remove`
