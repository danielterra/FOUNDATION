---
name: bug-fix
description: "Use when the user asks to fix a Foundation bug by IRI. Orchestrates the full pipeline through support, architect, backend/frontend developers, and QA; the bug is never closed without QA validation. Always invoke this skill when the user mentions a bug IRI."
---

# Bug Fix

## Specialist guidance

Include `.agents/guidance/architect.md`, `developer-backend.md`, `developer-frontend-ux.md`, and `qa.md` in their matching specialist briefs. Give `support` `.agents/guidance/product-workflow.md`, adding `ontology-modeling.md` for graph evidence or `ingestion.md` for import/message/WhatsApp/media bugs. Include `product-workflow.md` in architect/QA briefs, `ontology-modeling.md` for ontology semantics, `ingestion.md` for ingestion-related fixes, and `runtime-agents.md` for prompt or tool behavior.

## Escopo antes da triagem
- **Classifique o escopo antes de encaminhar ao Support:** Bug de capacidade reutilizável do Foundation segue este fluxo; falha confinada à configuração de uma aplicação sobre Foundation deve ser corrigida diretamente nos dados, automações ou widgets dessa aplicação e **não** vira `foundation:Bug`.
- Se a aplicação for apenas o cenário de reprodução de um defeito do núcleo, mantenha o Bug genérico e remova do registro os nomes, IRIs e dados pessoais da aplicação.

Skill que conduz um `foundation:Bug` por todo o pipeline do FOUNDATION, dentro do ciclo:

```
Pendente → [Support] Pronto para Dev → [Architect Triagem Brief] Em Progresso → [Devs] → [Architect Costura] Em Validação (QA) → [QA] Concluído
                                                                                                                                                (↘ Mudança Pendente)
```

O PO nunca fala com dev direto; o bug **nunca** é fechado sem passar pelo `qa`.

> **Por que a skill orquestra todos os passos:** por desenho deste fluxo a orquestração entre papéis permanece no agente principal. O `architect` (e qualquer outro agente) é sub-agente. A skill roda no agente Codex principal e dispara os subagentes especializados de forma explícita. Por isso o Modo Triagem do `architect` foi dividido em **Briefing** (devolve prompts) e **Costura** (recebe retornos) — esta skill faz a ponte entre os dois e dispara os devs.

---

## Pré-requisitos

A skill recebe a IRI do bug como argumento (ex. `foundation:Bug_1780369248862`). Se o usuário não informar, peça antes de prosseguir.

---

## Como executar

Esta skill é o orquestrador completo do pipeline de bug. O PO não investiga, não distribui, não corrige, não fecha — só aciona.

### Passo 1 — `support` produz o dossiê técnico

Invoque o agente `support` como subagente customizado (agente: `support`) com prompt auto-contido:

```
Bug: <IRI>

Tarefa: investigue conforme o protocolo do agente Support — reproduza o sintoma (ou descreva como reproduzir), siga a ordem AGENTS.md (logs → mensagens → DB → código), formule causa provável, mapeie camadas afetadas e arquivos suspeitos (path:linha), persista o dossiê no Bug e mova para `foundation:Status_1773079329634` (Pronto para Desenvolvimento).

Não corrija código. Não invoque outros agentes. Reporte de volta a esta skill o dossiê + indicação do próximo passo.
```

Se o `support` parar (app não rodando, IRI inválido, bug sem evidência coletável), reporte ao usuário e aguarde.

### Passo 2 — `architect` em Modo 3a (Triagem — Briefing)

Quando o `support` retorna com o bug em **Pronto para Dev** e dossiê preenchido, invoque o agente `architect` como subagente customizado (agente: `architect`):

```
Modo: Triagem de Bug — 3a Briefing

Bug: <IRI>

Tarefa: executar o Modo 3a (Briefing) do Modo Triagem conforme a sua persona:
- Ler o dossiê do `support` (causeAnalysis + stepsToReproduce + expectedBehavior + camadas afetadas).
- Decidir a fatia (developer-backend / developer-frontend / ambos).
- Mover o bug para `foundation:InProgress` via `replace_property_values`.
- Produzir um briefing PRONTO PARA EU DISPARAR a cada dev envolvido.

NÃO invoque os devs — eu (esta skill) faço isso. Devolva os briefings; eu disparo e reinvoco você em Modo 3b com os retornos.

Se o dossiê estiver incompleto, NÃO investigue — reporte para eu acionar o `support` de novo.

Reporte de volta a esta skill conforme o "Relatório final — Modo 3a" da sua definição.
```

Se o `architect` reportar que o dossiê está incompleto, retorne ao Passo 1.

### Passo 3 — Disparar os devs com os briefings

O `architect` devolve os briefings + a fatia (BE / FE / ambos). Aplique:

- **Apenas BE** → invoque `developer-backend` com o briefing.
- **Apenas FE** → invoque `developer-frontend` com o briefing.
- **Ambos** → invoque `developer-backend` e `developer-frontend` no MESMO bloco de tool calls (paralelo), cada um com o seu briefing.

Cada dev retorna o pacote no formato da sua persona (resumo do fix, arquivos `path:linha`, build verde, seção `## Como testar` da fatia).

**Build vermelho persistente após uma rodada de correção** → leve ao Passo 4 com flag de blocker para o architect decidir (em geral retraindo para Mudança Pendente).

### Passo 4 — `architect` em Modo 3b (Triagem — Costura)

Reinvoque o agente `architect` como subagente customizado (agente: `architect`) com os retornos dos devs:

```
Modo: Triagem de Bug — 3b Costura

Bug: <IRI>

Retornos dos devs (consolidados, no formato exato em que cada um devolveu):

### <Backend e/ou Frontend — conforme aplicável>
<colar os retornos completos>

Tarefa: executar o Modo 3b (Costura) conforme a sua persona:
- Validar que os builds estão verdes (vermelho de qualquer lado é blocker — me reporte).
- Concatenar `## Como testar` produzido pelo(s) dev(s) num único bloco anexado ao Bug (em `foundation:causeAnalysis` ou propriedade dedicada se existir).
- `add_property_values` em `foundation:changelog`: `<YYYY-MM-DD do contexto> — fix entregue. <BE/FE/ambos>: <arquivos>. Encaminhado ao QA.`
- `replace_property_values` em `foundation:hasStatus` ← `foundation:Status_1772600993751` (Em Validação (QA)).

Reporte de volta a esta skill conforme o "Relatório final — Modo 3b" da sua definição.
```

### Passo 5 — `qa` valida e fecha (ou abre regressão)

Quando o `architect` retorna com o bug em **Em Validação (QA)**, invoque o agente `qa` como subagente customizado (agente: `qa`):

```
Tarefa: valide o Bug <IRI> conforme o protocolo de validação de Bug do QA — rode a suíte (cargo test + npm run check), reproduza os stepsToReproduce e confirme que o sintoma não acontece mais e que o comportamento bate com `expectedBehavior`. Analise logs durante a reprodução.

Decisão:
- ✅ Sintoma não reproduz + comportamento esperado + suíte verde → fechar o bug em `foundation:Completed` com veredito QA em `causeAnalysis`.
- ❌ Ainda reproduz ou regressão nova → registrar Bug novo (regressão / fix incompleto) e devolver o original para `foundation:Status_1773581282341` (Mudança Pendente).
- ⚠️ Manual → manter Em Validação (QA) e pedir confirmação do usuário.

Se o bug estava ligado a uma US (`bugOfUserStory`), sinalize se a US precisa voltar para Em Validação também.

Não invoque outros agentes. Reporte de volta a esta skill o veredito.
```

### Passo 6 — Reportar ao usuário

Repasse o veredito do QA ao usuário com convite explícito ao próximo passo:
- Veredito ✅ → bug fechado, nada a fazer.
- Veredito ❌ → bug novo registrado; rode `$bug-fix <IRI do novo bug>` para reabrir o ciclo.
- Veredito ⚠️ → guia de teste manual; aguardar confirmação do usuário antes de fechar.

---

## Regras

- **NEVER** invoque o `architect` na esperança de que ele dispare os devs — o `architect` é sub-agente e NÃO pode invocar outros sub-agentes. Quem dispara é esta skill.
- **NEVER** invoque `developer-backend`, `developer-frontend` ou `support` fora da ordem prescrita — `support` antes, `architect` (Briefing) depois, devs, `architect` (Costura), `qa` por último.
- **NEVER** feche o bug aqui — Concluído é responsabilidade exclusiva do `qa` após validação.
- **NEVER** pule o `support` mesmo que o bug pareça "óbvio" — o dossiê é o input do Arquiteto, não uma formalidade.
- **NEVER** pule o `qa` mesmo que o fix pareça trivial — todo bug (e toda US) passa pelo QA antes de fechar.
- **ALWAYS** passe a IRI do bug exatamente como o usuário forneceu.
- **ALWAYS** passe ao Modo 3b os retornos dos devs **na íntegra** — o architect precisa do material bruto para validar builds e consolidar o `## Como testar`.
- **ALWAYS** lembre-se: a orquestração entre papéis permanece nesta skill, executada pelo agente principal.
- **ALWAYS** responda ao usuário em português (AGENTS.md).
