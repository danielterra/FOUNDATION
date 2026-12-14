---
name: deps-check
description: "Use when the user asks to check for available dependency updates in FOUNDATION — phrases like \"verifica atualizações de dependências\", \"o que tem pra atualizar\", \"tem versão nova das libs\", \"deps desatualizadas\". Runs the Rust deps-check binary (npm + Cargo) and presents the report. Same check that runs automatically on the first session of each day."
---

# Deps Check

Relatório de atualizações disponíveis nas dependências do FOUNDATION (frontend `package.json` via npm + backend `src-tauri/Cargo.toml` via Cargo).

## Como rodar
1. Execute `npm run check:deps`.
2. Apresente o relatório retornado ao usuário **em português, de forma concisa**, mantendo a tabela do npm e as linhas do Cargo.

## Regras
- NUNCA atualize dependências automaticamente — este relatório é apenas informativo.
- Never add or retain third-party source inside this repository. Prefer Cargo registry releases; use an immutable upstream Git revision when the required release is not published. Use a Git fork only when the upstream API cannot provide essential behavior and a Foundation-side adapter is insufficient; never copy the fork into this repository. Flag Cargo `path` entries into `vendor/` as violations of this principle, but do not replace them automatically without validating API and behavior compatibility.
- SEMPRE deixe a decisão de atualizar com o usuário; se ele pedir, lembre que bumps **major** podem quebrar a build e devem ser feitos com cuidado, verificando o que mudou de antemão (breaking changes)
- O mesmo binário roda no hook `SessionStart` (modo `--hook`), automaticamente na primeira sessão de cada dia. Esta skill é o gatilho manual.
