---
name: userstory-implement
description: "Implement a Foundation User Story in Planejado or Pronto para Desenvolvimento, or run a quick fix for an existing criterion in Mudança Pendente or Em Progresso when the approved plan still covers it. The primary agent coordinates architect briefing, developer execution, architect integration, and independent QA. Quick fixes use the owning developer and focused QA with evidence and status readback."
---

# Implement User Story

## Specialist guidance

Include these role guides in the self-contained briefs sent to subagents:
- `architect`: `.agents/guidance/architect.md`
- Include `.agents/guidance/product-workflow.md` in architect and QA briefs; include `ontology-modeling.md` whenever ontology semantics or class selection matter.
- `developer-fullstack`: `.agents/guidance/developer-fullstack.md`, including its backend/frontend technical references; add `ingestion.md` or `runtime-agents.md` when relevant.
- `qa`: `.agents/guidance/qa.md`; add `ingestion.md` when relevant.

Skill que executa uma `foundation:UserStory` já planejada e a entrega para validação do QA, transitando dentro do ciclo de vida oficial:

```
Planejado / Pronto para Dev → Em Progresso → Em Validação (QA) → (QA valida) → Concluído
                                                              (↘ Mudança Pendente / Bloqueado / Rejeitado)
```

This skill covers **Planned → In Progress → In QA**. The full-stack developer visually inspects the built app before handoff; QA independently validates visual and non-visual ACs and records evidence. Use the integrated browser, never Safari; if unavailable, report the blocker to the primary agent.

> **Por que a skill orquestra os devs (em vez de o architect chamar):** por desenho deste fluxo a orquestração entre papéis permanece no agente principal. O `architect` é um sub-agente. A skill roda no agente Codex principal e dispara os subagentes especializados de forma explícita. Por isso o protocolo de Execução do `architect` foi dividido em **Briefing** (devolve prompts) e **Costura** (recebe retornos) — esta skill faz a ponte entre os dois.

---

## Pré-requisitos

Resolve the existing User Story IRI in Foundation MCP before dispatch. If the user did not supply it, search by request context; never ask the user for an IRI. If no matching record exists, offer to create it.

## Gate obrigatório — nenhum desenvolvimento fora do produto registrado

Before dispatch, resolve the Feature or User Story in Foundation MCP using the product workflow guide. Verify the request against the Feature, User Story, complete set of linked acceptance criteria, approved plan, and current statuses. If the criteria leave a scope gap, stop execution. The primary agent updates the product records as PO, reads back the saved text, links, and statuses, and uses `$userstory-plan` before development resumes.

O único atalho é QUICK-FIX para corrigir uma violação comprovada de AC já aprovado e coberta pelo plano vigente. QUICK-FIX não pode introduzir requisito, comportamento, arquitetura, modelo de dados ou postura de segurança novos. Em qualquer outro caso, siga o fluxo completo PO (agente principal) → Architect/UX quando aplicável → desenvolvedor dono da fatia → Architect costura → QA. QA registra evidência e atualiza/readback dos status de cada AC e da US; implementação ou changelog nunca substituem validação.

---

## Caminho rápido — correção dentro de escopo aprovado

Use este caminho quando a mudança corrige um defeito que viola um AC existente, permanece no escopo da mesma US e não altera requisitos, arquitetura, modelo de dados ou postura de segurança.

1. O architect faz uma checagem curta do AC, do plano existente, do dono da fatia e das verificações necessárias. Se o plano existente cobre a correção, não repetir o planejamento completo nem criar US/AC. Se não cobre, retornar ao fluxo completo de planejamento.
2. Skip a separate UX review only when the fix does not change visible interaction, visual language, or accessibility. Changes to any of these areas still require the appropriate UX review. The full-stack developer inspects the built app and QA validates independently using the integrated browser.
3. O architect confirma as pré-condições e a transição de status necessária; o agente principal dispara somente o desenvolvedor dono da área.
4. Depois dos checks do desenvolvedor, chamar o architect imediatamente para costura, registrar changelog e passos de teste, e encaminhar para QA.
5. O desenvolvedor atualiza cada AC atribuído para Em Desenvolvimento ao começar e Implementado após concluir código e checks; a costura lê esses status. QA move cada AC para Em Validação ao iniciar o teste e registra Concluído/Rejeitado/Bloqueado conforme evidência. Leia de volta todos os status. ACs bloqueados por outras dependências não podem ser marcados Concluídos.

O caminho rápido não elimina propriedade dos especialistas, checks, QA, evidência ou leitura de status; reduz apenas handoffs de planejamento que repetiriam um plano ainda válido. Ele pode começar com a US em `Mudança Pendente` ou `Em Progresso`, desde que o architect confirme que a correção já está coberta por um AC e pelo plano aprovado. Para `Mudança Pendente`, o architect a move para `Em Progresso` imediatamente antes da implementação. Se o plano não cobre o trabalho ou o problema revela uma lacuna de requisito, usar o fluxo completo e retornar a US para planejamento.

## Como executar

### Passo 1 — Acionar o Arquiteto em Modo 2a (Briefing)

Invoque o agente `architect` como subagente customizado (agente: `architect`) com prompt auto-contido. No fluxo completo, ele valida estado, move a US para Em Progresso, lê o `implementationPlan` e devolve **briefings prontos** por dev. No caminho rápido, use a checagem curta descrita acima; não exija um plano novo nem briefings de fatias que não serão executadas.

Modelo de prompt para o `architect`:

```
Modo: Execução — 2a Briefing

US: <IRI da User Story>

Tarefa: executar o Modo 2a (Briefing) do Modo Execução conforme a sua persona:
- Validar pré-condições: no fluxo completo, status em Planejado / Pronto para Dev e `implementationPlan` preenchido com seção "Fatia de execução"; no caminho rápido, status em Mudança Pendente / Em Progresso e AC + plano existente cobrindo a correção.
- Ler a lista atual de ACs e status via MCP; confirmar que todos têm status, pertencem ao escopo da US e serão cobertos pelo plano. Se um AC foi criado/alterado após QA ou conclusão, encaminhar a US para Mudança Pendente e replanejar antes de iniciar.
- Mover a US para `foundation:InProgress` via `replace_property_values`.
- Ler `capability` / `benefit` / `acceptanceCriteria` / `implementationPlan` inteiros.
- Identificar toda a fatia de execução, inclusive backend, frontend e dependências internas.
- Produzir um único briefing PRONTO PARA EU DISPARAR ao `developer-fullstack`, incluindo a seção `## UX/UI` INTEIRA quando aplicável e todas as IRIs/ACs atribuídos.

NÃO invoque os devs — eu (esta skill) faço isso. Devolva o briefing; eu disparo e reinvoco você em Modo 2b com os retornos consolidados.

Se o plano estiver errado/incompleto, NÃO desvie — retraia para `foundation:Status_1773581282341` (Mudança Pendente) e reporte para eu devolver ao PO.

Reporte de volta a esta skill conforme o "Relatório final — Modo 2a" da sua definição.
```

### Passo 2 — Disparar o desenvolvedor full stack

Invoque um único `developer-fullstack` com o briefing completo do arquiteto, incluindo todos os ACs, arquivos/limites de propriedade, contratos e spec UX quando aplicável. Ele resolve a sequência interna e integra frontend/backend, investiga e corrige problemas dentro do escopo, e retorna um relatório único com status, checks, observação visual e como testar. Não divida em handoffs entre frontend e backend. Se houver blocker material ou erro persistente, retorne ao arquiteto para decidir.

### Passo 3 — Acionar o Arquiteto em Modo 2b (Costura)

Reinvoque o agente `architect` como subagente customizado (agente: `architect`) com os retornos dos devs.

Modelo de prompt:

```
Modo: Execução — 2b Costura

US: <IRI da User Story>

Retornos dos devs (consolidados, no formato exato em que cada um devolveu):

### Full stack (`developer-fullstack`)
<colar o retorno completo com arquivos, checks, aderência UX, evidência visual e como testar>

Tarefa: executar o Modo 2b (Costura) conforme a sua persona:
- Validar que os builds estão verdes (vermelho de qualquer lado é blocker — me reporte).
- Validar cobertura de AC (a soma das fatias cobre todos os AC).
- Comparar a lista planejada com todos os ACs atuais da ontologia; ausência, duplicidade ou critério sem cobertura bloqueia a costura até replanejamento.
- Confirm the `developer-fullstack` handoff lists code checks, visual observations, and reproducible steps for each visual AC in the built app.
- Consolidate `## How to test` with visual validation items from the plan's `## UX/UI` section so QA can independently exercise each AC in the integrated browser.
- Atualizar `foundation:changelog` via `add_property_values` com a entrega de hoje (data atual: <YYYY-MM-DD do contexto>).
- Persistir plano (com `## Como testar` consolidado) + status `foundation:Status_1772600993751` (Em Validação (QA)) numa única `replace_property_values`.
- Não alterar status da Feature; na costura, mover a US apenas para o estágio de QA definido pelo fluxo. Não declarar AC validado: verificar que o desenvolvedor atualizou os estados de implementação dos ACs atribuídos (Em Desenvolvimento/Implementado) e entregar as evidências ao QA.

Reporte de volta a esta skill conforme o "Relatório final — Modo 2b" da sua definição.
```

### Passo 4 — Acionar QA imediatamente

Assim que a costura mover a US para Em Validação (QA), invoque o agente `qa` nesta mesma execução. Não deixe a validação como uma ação que o usuário precisa lembrar de pedir.

Prompt mínimo para QA:

```
 Validate User Story <IRI> against its current ACs and the `## How to test` section of `implementationPlan`. Run required checks and validate each AC with concrete evidence. For visual ACs, independently exercise the locally built app using the integrated browser, never Safari; report a blocker if unavailable. Persist each AC's status and evidence as soon as its individual result is confirmed; do not wait for the full suite before updating already-decided ACs. Read back each persisted status through MCP. At the end of the validation round, persist the parent status too: Completed if all ACs passed and required checks are green; Pending Change if an AC failed and needs a fix; Blocked if work cannot continue without external action or evidence/changelog cannot be persisted. For Blocked, record the exact action needed to unblock validation. Use In QA only while validation is active. Record evidence in the changelog and verify it by readback; if the direct read is truncated, search for the value. Re-read the parent and every AC before reporting.
```

QA owns AC validation and completion; for UI, it independently inspects the integrated browser. Developers record implementation statuses, and the architect/orchestrator does not change User Story status during implementation.

### Passo 5 — Lidar com blockers vindos do architect ou QA

Se o `architect` em Modo 2b sinalizar blocker (build vermelho persistente, cobertura de AC incompleta, plano divergente), repasse ao usuário com o briefing pronto para a correção (que vem do architect) e aguarde decisão antes de continuar. Se QA devolver a US como Blocked ou Mudança Pendente, informe a causa e o próximo passo; não restaure o status sem remover o blocker e executar nova validação.

### Passo 6 — Reportar ao usuário

Repasse o relatório final do QA ao usuário, incluindo o status lido de volta da US e de cada AC. Se concluído, confirme que a US e todos os ACs estão Concluídos. Se bloqueado, informe a condição externa concreta e a ação necessária para retomar.

Não faça commit nem push — `$code-commit` é skill separada e o usuário decide quando consolidar.

---

## Regras

- **NEVER** implement a US until its scope is confirmed as reusable Foundation behavior; if it only changes one configured application, stop before dispatching developers and apply the change directly to that application's ontology, automation, or widget spec.
- **ALWAYS** sanitize application-specific examples and personal data from generic Foundation plans, test evidence, and changelogs.
- **NEVER** invoque o `architect` na esperança de que ele dispare os devs — o `architect` é sub-agente e NÃO pode invocar outros sub-agentes. Quem dispara é esta skill.
- **NEVER** invoque o `ux` aqui — UX só entra no Planejamento. A spec dele já está no plano como contrato.
- **NEVER** mova status, edite o `implementationPlan` ou rode `cargo`/`npm` aqui — tudo isso é responsabilidade do `architect` (status / plano) e dos devs (build).
- **NEVER** move directly to `Completed` — QA closes the story only after evidence for all criteria and required checks. QA independently validates visual ACs in the built app using the integrated browser and records evidence.
- **ALWAYS** atribua toda a fatia à mesma pessoa desenvolvedora full stack; ela decide a ordem interna.
- **ALWAYS** passe a IRI da US aos agentes exatamente como o usuário forneceu — não troque por outra US "parecida".
- **ALWAYS** passe ao Modo 2b os retornos dos devs **na íntegra** — o architect precisa do material bruto para validar builds, cobertura de AC e consolidar o `## Como testar`.
- **ALWAYS** lembre-se: a orquestração entre papéis permanece nesta skill, executada pelo agente principal.
- **ALWAYS** responda ao usuário em português (AGENTS.md).
