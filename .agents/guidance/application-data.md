# Application Data Guidance

Read only when the user asks to inspect or change their personal financial ontology data, budgets, or bank imports. These rules apply to local application data, not generic Foundation platform behavior.
## Application-level financial widgets
- ALWAYS calculate monthly statement balance as the opening balance plus cumulative posted movements through the cutoff; use zero when opening balance is unset and surface reconciliation gaps.
- ALWAYS keep the monthly statement summary visible while validating its calculations, with a clear validation label.
- ALWAYS show total inflows, total expenses, and the account balance at the end of the selected month in the monthly statement widget.
- ALWAYS order a monthly financial overview as opening balance, income, expenses, and result, followed by unpaid/unreceived obligations, category breakdown, and a transaction ledger.
- ALWAYS keep detailed transaction ledgers out of the MonthlyBudget overview; link to a dedicated monthly statement entity so users open the full list only when needed.
- ALWAYS preserve the monthly budget widget as the sole user-owned dynamic widget during semantic contract resets; other dynamic widget specs are disposable test fixtures and may be removed when needed.

## Application-level financial operations
- ALWAYS keep the current Nubank credit-card import deduplication in place until the user requests occurrence-counting behavior.
- ALWAYS treat Nubank PF and Daniel's Nubank Personal Account as the same bank account; keep a single canonical personal Nubank account.
- ALWAYS treat personal financial reconciliation, account ownership, and budget configuration as application work through ontology and existing automations; NEVER create User Stories or invoke Foundation/core development workflows for this demand.
- ALWAYS scope each MonthlyBudget to one person or organization; explicitly link bank accounts to their owner and filter budget transactions and cash balances through that owner's accounts. Personal accounts belong to ThisUser; business accounts belong to their organization.
- ALWAYS use the existing Foundation Nubank/C6 bank statement import automation when importing statements; inspect its configuration and existing import requests before running it.
- ALWAYS check Foundation email and attachments for bank statements already sent before asking the user to resend them.
- ALWAYS use foundation:MonthlyBudget to verify financial reconciliation totals and opening/closing balances.
- ALWAYS treat C6 Bank PF and C6 Bank - Conta Corrente as the same bank account; use a single canonical account for imports and budgets.
- ALWAYS reconcile C6 cash using the statement's accounting date and official daily balance; preserve the original posting date and distinguish accounting-period cutoff from a balance printed beside a differently dated row.
- ALWAYS reconcile C6 card endings 1748, 5715, 5862, and 6108 under the same credit account and shared statement; preserve the card ending on each imported line.
- ALWAYS automate recurring credit-card statement imports and matching with deterministic rules to avoid manual work and repeated AI token use.
- ALWAYS use the bank statement's transaction identifier and description as the source of truth for transaction classification; count card bill payments once as bank transfers.
- ALWAYS reconcile financial history month by month against bank statement balances; preserve historical records and re-import missing transactions instead of clearing prior months for the November 2026 reconciliation.

- ALWAYS preserve the concurrent agent's Foundation/core code-review work; keep this financial application task limited to live ontology, data, and automations, without source-code changes.

