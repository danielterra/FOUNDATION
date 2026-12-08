---
name: userstory-plan
description: "Plan one Foundation User Story through applicable approval gates: PO scope, UX spec when UI is involved, then an Architect plan before developer dispatch. The primary Codex agent orchestrates specialists and records approvals."
---

# Plan User Story

## Specialist guidance

The primary Codex agent consults `.agents/guidance/product-owner.md` for scope/story language and confirms the explicit Feature/User Story IRI and recorded AC coverage before dispatch. Include `.agents/guidance/architect.md` and `.agents/guidance/product-workflow.md` in the architect brief. Include `.agents/guidance/developer-frontend-ux.md` in the UX brief when the story touches UI; include `.agents/guidance/ontology-modeling.md` for schema decisions and `ingestion.md` for ingestion or integration work.

Skill que conduz uma `foundation:UserStory` pelos gates aplicáveis de aprovação até **Planejado**:

```
Pendente → Aguardando aprovação do escopo → UX em elaboração → Aguardando aprovação de UX (quando aplicável)
        → Arquitetura em elaboração → Aguardando aprovação da arquitetura → Planejado → Pronto para Dev → Em Progresso → Concluído
                                                                          (↘ Bloqueado / Cancelado / Rejeitado)
```

Esta skill conduz uma Story pelos gates PO, UX (quando aplicável) e Arquitetura. Os gates são estados da própria User Story via `foundation:hasStatus`; não existe propriedade paralela de aprovação. O plano é gravado após as aprovações aplicáveis, usando a exceção para mudanças simples e exatas definida abaixo.

> **Por que a skill orquestra `ux` + `architect` aqui (em vez de o architect chamar `ux` sozinho):** por desenho deste fluxo a orquestração entre papéis permanece no agente principal. As skills, ao contrário, rodam no main loop do Codex principal e PODEM disparar sub-agentes. Por isso a orquestração mora aqui.

---

## Pré-requisitos

A skill recebe a IRI da User Story como argumento (ex. `foundation:UserStory_1778074850125`). Se o usuário não informar, peça antes de prosseguir.

## Gate obrigatório — requisito registrado antes do plano

Before planning, resolve the Feature or User Story in Foundation MCP using the product workflow guide. Verify that the current Feature → User Story → linked criteria cover the requested behavior. For new or changed behavior, the primary agent resolves the product scope as PO and reads back the saved text, links, and status. New or changed criteria stay Pending until the primary agent verifies them. A story already in validation or Completed must return to Pending Change before replanning. Dispatch architecture or development only after confirming the record, links, and status.

Este gate não cria trabalho de produto para comportamento exclusivo de uma aplicação configurada sobre o Foundation; nesse caso, siga a regra de escopo abaixo e altere apenas a ontologia/automação/widget daquela aplicação.

## Refactor discovery gate

If a request is framed as a refactor/performance objective and the cause or required implementation is not established, pause normal PO/UX/Architecture planning and first commission a bounded evidence-only investigation. Use Support to reproduce a reported defect and Architect for architectural/performance analysis; involve only the smallest appropriate set. They may inspect code/runtime behavior and run focused existing tests, comparable benchmarks, or isolated non-shipping probes, but must not implement production changes or expand/persist Feature/User Story/AC scope. Require reproducible findings, a measurable baseline when feasible, affected paths, constraints, and options with risks. After evidence identifies the answer, the primary agent updates the applicable scope/status and resumes normal PO → UX (when applicable) → Architect planning and approval. If no code change is needed, report and stop. Do not use this gate to reopen an unrelated paused goal.

## Aprovação obrigatória antes de cada passagem

### Exceção para mudanças simples e exatas

Quando o usuário já descreveu claramente um ajuste simples, de baixo risco e sem trade-off material, trate a solicitação direta como aprovação do escopo PO e não peça confirmações intermediárias separadas para PO, UX ou Arquitetura. Ainda obtenha os drafts dos especialistas aplicáveis, integre-os ao plano e registre o resultado antes de despachar desenvolvimento. Mantenha os gates explícitos quando houver ambiguidade, conflito com contrato aprovado, decisão de produto, alteração de dados/segurança/migração ou impacto entre componentes. Se surgir uma nova decisão material durante o planejamento, pare apenas nessa decisão e peça a confirmação necessária.

1. **PO:** normalmente, coloque a Story em `foundation:Status_1796656263420` (Aguardando aprovação do escopo), apresente uma User Story e seus ACs ao usuário e aguarde aprovação explícita. Na exceção simples e exata acima, trate o pedido como aprovação do escopo e registre essa decisão sem esperar outra resposta. Trabalhe uma Story por vez.
2. **UX (somente para histórias com interface):** após a aprovação PO aplicável, mude a Story para `foundation:Status_1796656618508` (UX em elaboração) e solicite a especificação UX. Normalmente, quando o rascunho estiver pronto para revisão, mude para `foundation:Status_1796656263436` (Aguardando aprovação de UX), apresente-o integralmente e aguarde aprovação explícita antes de invocar o Architect. Na exceção simples e exata, registre o rascunho aprovado pelo agente principal e siga direto para Arquitetura sem aguardar resposta. Se a UX exigir mudança de escopo, volte ao gate do PO.
3. **Architect:** após as aprovações anteriores aplicáveis, coloque a Story em `foundation:Status_1796657053175` (Arquitetura em elaboração) e solicite o plano como rascunho. Normalmente, quando estiver pronto para revisão, coloque-a em `foundation:Status_1796656263449` (Aguardando aprovação da arquitetura) e aguarde aprovação explícita. Na exceção simples e exata, registre o plano aprovado pelo agente principal e avance diretamente para `foundation:Status_1772596341042` (Planejado). Por padrão, `feature-plan` coordena drafts de todas as histórias do conjunto e os retém para uma revisão em batch; apresente um único plano quando o escopo for intencionalmente uma US. O Architect não persiste plano nem avança status. Registre as aprovações aplicáveis no changelog. Não despache desenvolvimento nesta skill; a implementação começa em `$userstory-implement`. Se o Architect mudar escopo de produto/UX, volte ao gate correspondente.

Para histórias sem interface, pule apenas UX. Nunca agrupe várias Stories em uma mesma aprovação. Uma aprovação anterior só vale se o artefato não mudou.

---

## Como executar

### Passo 1 — Decidir se UX é necessário (heurística)

Antes de chamar o architect, faça uma leitura rápida da US:

1. `describe_individual([<US IRI>])` — capture `capability`, `acceptanceCriteria`, `userRole`, `partOfFeature` e `hasStatus`; leia também IRIs e status de cada AC atual.
2. Confirme que a US está em Pendente, Mudança Pendente ou em replanejamento explicitamente solicitado, que a lista de AC está completa e que todos os ACs têm status. Se um AC foi criado ou alterado após validação/conclusão, assegure a transição da US para Mudança Pendente antes de planejar.

A **heurística de UX dispara** quando QUALQUER destes for verdadeiro:

- `capability` ou qualquer item de `acceptanceCriteria` menciona: interface, widget, tela, formulário, visualização, página, view, botão, modal, sidebar, dashboard, inspetor, chat, lousa, blackboard, ícone, hover, click, drag, input, picker, select, checkbox, accordion, popup, toast, NotificationBell, header.
- `userRole` aponta para `foundation:Persona_1772476248172` (João — não-técnico) ou `foundation:Persona_1773783644387` (Daniel — power user) **com qualquer menção a interação visível** nos AC.
- A US, pela `capability` + AC, claramente exige tocar em `src/**` (componentes Svelte, rotas, stores de UI).

If no criterion triggers, mark "UX: not applicable (backend-only story)" and continue to Step 3. For an existing User Story, also invoke UX whenever a requirement change or feedback alters visible behavior; do not limit UX review to initial planning.

### Passo 2 — Quando UX é necessário, invocar o agente `ux` PRIMEIRO

Invoque o agente `ux` como subagente customizado (agente: `ux`) com prompt **auto-contido** (o sub-agente não verá esta conversa). Para o briefing, monte rapidamente o contexto:

- `describe_individual` da Feature (via `partOfFeature`) → `solvesProblem`, `successCriteria`.
- `describe_individual` do Project (via `partOfProject` da Feature) → `hasObjective`, `usesMethodology`.

Prompt para o `ux`:

```
Modo: Spec UX

US: <IRI da User Story>

Contexto:
- Produto: <label do Project> (<IRI>)
- Funcionalidade: <label da Feature> (<IRI>)
- História: "Como <userRole label> quero <capability> para <benefit>"
- Critérios de Aceitação:
  1. <AC #1>
  2. <AC #2>
  ...

Decisão de arquitetura preliminar (alto nível, sem código): nenhuma ainda — esta skill ainda não chamou o `architect`. Foque na forma de uso (componentes a reutilizar, wireframe, estados, acessibilidade). O `architect` vai correlacionar a sua spec à arquitetura no próximo passo.

Tarefa: produza a seção `## UX/UI` no formato definido na sua persona — componentes a reutilizar (paths reais), wireframe textual inequívoco, fluxo de interação, estados loading/vazio/erro/sucesso, acessibilidade, heurísticas Nielsen aplicadas, mapeamento AC↔UX, e a lista "Validação pelo usuário" com 3-6 itens binários observáveis.

Princípio obrigatório de composição: defina o objetivo principal de cada tela/etapa e sua ação primária. Não acumule tarefas distintas (por exemplo, mostrar a configuração atual e pesquisar/comparar um catálogo extenso) na mesma tela quando uma etapa focada puder separar o fluxo. Use revelação progressiva para detalhes, preserve o contexto ao entrar em modal/painel secundário e forneça uma saída clara. Na spec, inclua uma frase de objetivo por tela e justifique qualquer tela que combine mais de uma tarefa.

Devolva APENAS a seção `## UX/UI` em Markdown pronta para embutir no `implementationPlan`. NÃO persista nada na ontologia. Reporte de volta a esta skill o resultado dessa única seção.
```

Se o `ux` parar (US sem AC suficiente, contexto faltando), repasse ao usuário e aguarde — não avance para o Passo 3. Depois da entrega UX, apresente a spec para aprovação conforme os gates aplicáveis; na exceção simples e exata, registre a decisão sem exigir resposta separada antes de chamar o Architect.

### Passo 3 — Invocar o agente `architect` em Modo Planejamento

Invoque o agente `architect` como subagente customizado (agente: `architect`) com prompt auto-contido. **Quando o Passo 2 rodou**, inclua a seção `## UX/UI` retornada pelo `ux` no prompt para o architect embutir direto no `implementationPlan`. **Quando o Passo 2 foi pulado** (heurística não disparou), avise o architect que UX não se aplica.

Modelo de prompt para o `architect`:

```
Modo: Planejamento

US: <IRI da User Story>

UX/UI: <um destes três modos>
  (A) "Já produzida — embuta esta seção no `implementationPlan`:" + <colar a seção `## UX/UI` retornada pelo agente `ux` no Passo 2>
  (B) "Não aplicável (US backend pura)."
  (C) "Pendente — caso a sua análise de arquitetura confirme que toca interface e a heurística desta skill falhou em detectar, devolva o briefing para `ux` que esta skill vai disparar."

Tarefa: planejar a arquitetura desta US conforme o protocolo do Modo 1 — carregar contexto Projeto → Feature → História, validar invariantes (capability/benefit/acceptanceCriteria preenchidos), mapear estado atual no codebase em modo leitura, enumerar pelo menos 2 alternativas, decidir, e produzir o desenho completo no formato definido na sua persona (Contexto / Estado atual / Decisão de arquitetura / Inventário explícito Criar-Modificar-Remover / Mapeamento por camada / UX/UI conforme acima / Fluxo end-to-end / Alternativas / Trade-offs / Riscos / ACs↔Arquitetura / Fatia de execução).

Retorne o plano como rascunho ao agente principal. NÃO persista `foundation:implementationPlan` nem altere o status. O agente principal apresenta o rascunho ao usuário e aguarda a aprovação aplicável; para uma mudança simples e exata, pode registrar a decisão sem esperar outra resposta. Depois grava o plano/status `foundation:Status_1772596341042` (Planejado) e o changelog. Não despache o desenvolvedor. A implementação começa em `$userstory-implement`.

Se faltar capability, benefit ou acceptanceCriteria, NÃO planeje — pare e reporte.

Reporte de volta a esta skill em até 8 linhas conforme o "Relatório final — Modo 1" da sua definição.
```

### Passo 4 — Caso o architect peça UX a posteriori

Se o `architect` retornar dizendo "preciso da seção UX/UI" (heurística desta skill falhou em detectar; ele detectou no protocolo dele) e devolver o briefing para o `ux`:

1. Dispare o agente `ux` com o briefing exato que o architect devolveu.
2. Apresente a seção UX ao usuário e aguarde a aprovação aplicável; na exceção simples e exata, registre a decisão sem esperar resposta separada.
3. Reinvoque o `architect` em Modo Planejamento com a seção aprovada. Ele retorna somente um plano draft; o agente principal apresenta o plano ao usuário, aguarda aprovação e só então persiste o plano/status.

### Passo 5 — Reportar e aguardar aprovação

Mostre ao usuário o plano completo do `architect` como rascunho e obtenha a aprovação aplicável. Na exceção simples e exata, o agente principal registra a decisão sem esperar resposta separada. Não informe que foi gravado e não inicie desenvolvimento antes de concluir o gate aplicável.

---

## Regras

- **NEVER** plan or create a Foundation UserStory for an application configured on top of Foundation; apply that application's ontology, automation, or widget spec directly. Plan only reusable Foundation platform behavior.
- **ALWAYS** verify the story delivers a reusable Foundation capability before UX or architecture planning; stop if it only describes one configured application's behavior.
- **NEVER** invoque `developer-fullstack` daqui — eles só entram em Execução (`$userstory-implement`).
- **NEVER** invoque o `architect` antes de resolver a heurística de UX (Passo 1) — economiza um round-trip.
- **NEVER** persista plano/status antes da aprovação aplicável ao plano do Architect. Na exceção simples e exata, o agente principal registra a decisão e grava o plano; o Architect devolve somente um rascunho.
- **NEVER** invente IRIs de status — o architect usa `foundation:Status_1772596341042` (Planejado).
- **NEVER** crie a User Story se ela não existir — esta skill é só de planejamento.
- **ALWAYS** passe a IRI da US aos agentes exatamente como o usuário forneceu.
- **ALWAYS** lembre-se: a orquestração entre papéis permanece nesta skill, executada pelo agente principal.
- **ALWAYS** responda ao usuário em português (AGENTS.md).
