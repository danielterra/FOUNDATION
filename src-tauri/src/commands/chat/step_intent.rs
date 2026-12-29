// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798553558110
// @ac foundation:AcceptanceCriterion_1798553558141
//! Presentation only. A purpose describes the expected outcome, never a decision
//! to call a tool. Only these codes cross the UI boundary, not the source text.
use crate::commands::chat_storage::ContentBlock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Purpose {
    ApplicationsStatus,
    ScopeReview,
    Report,
    ReviewResults,
    ReviewError,
}

/// Unknown, negated or mixed requests keep the neutral state. Do not read
/// assisted text, retrieved documents, past turns or private model channels.
fn requested(text: &str) -> Option<Purpose> {
    if text.len() > 2048 || text.contains(['<', '>']) {
        return None;
    }
    let lower = text.to_lowercase();
    let words: Vec<_> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |candidates: &[&str]| words.iter().any(|w| candidates.contains(w));
    if has(&[
        "não", "nao", "sem", "exceto", "not", "except", "ignore", "ignorar",
    ]) {
        return None;
    }
    let applications = has(&[
        "candidatura",
        "candidaturas",
        "jobapplication",
        "jobapplications",
    ]) || (has(&["vagas"]) && has(&["apliquei", "aplicamos", "candidatei"]));
    let status = has(&[
        "andamento",
        "status",
        "situação",
        "retorno",
        "retornos",
        "etapa",
        "etapas",
    ]);
    let scope = has(&["escopo"]) && has(&["projeto", "versão", "lançamento", "project"]);
    let report = has(&["relatório", "relatorios", "relatórios", "report"])
        && has(&[
            "gere", "gerar", "prepare", "preparar", "produza", "produzir", "crie", "criar",
            "entregar",
        ]);
    match (applications && status, scope, report) {
        (true, false, _) => Some(Purpose::ApplicationsStatus),
        (false, true, false)
            if has(&[
                "revise", "revisar", "revisão", "analise", "analisar", "avalie", "avaliar",
            ]) =>
        {
            Some(Purpose::ScopeReview)
        }
        (false, false, true) => Some(Purpose::Report),
        _ => None,
    }
}

pub(crate) fn delegated(description: &str) -> Option<Purpose> {
    // Only a declared deliverable can refine the purpose. Do not inspect tool
    // arguments, an arbitrary task title, or the contents of a returned report.
    let (instruction, expected) = description.rsplit_once("\n\nExpected result\n")?;
    match (requested(instruction), requested(expected)) {
        (Some(a), Some(b)) if a != b => None,
        (a, b) => a.or(b),
    }
}

pub(super) fn for_step(content: &[ContentBlock]) -> Option<Purpose> {
    if let [ContentBlock::Text { text }] = content {
        return requested(text);
    }
    if content.is_empty()
        || !content
            .iter()
            .all(|b| matches!(b, ContentBlock::ToolResult { .. }))
    {
        return None;
    }
    if content.iter().any(|b| {
        matches!(
            b,
            ContentBlock::ToolResult {
                is_error: Some(true),
                ..
            }
        )
    }) {
        Some(Purpose::ReviewError)
    } else if content.iter().all(|b| {
        matches!(
            b,
            ContentBlock::ToolResult {
                is_error: Some(false),
                ..
            }
        )
    }) {
        Some(Purpose::ReviewResults)
    } else {
        None
    }
}

pub(crate) fn action(name: &str, reason: &str) -> Option<String> {
    let label = super::safe_action_label(reason)?;
    let verb = label.split_whitespace().next()?;
    let matches_action = match name {
        "delegate_task" | "delegate_subtask" => matches!(verb, "Delegando" | "Encaminhando"),
        "run_automation" => verb == "Executando",
        "assert_individual" => matches!(verb, "Criando" | "Registrando" | "Atualizando"),
        "replace_property_values" | "add_property_values" => {
            matches!(verb, "Atualizando" | "Registrando")
        }
        "search"
        | "describe_individual"
        | "describe_class"
        | "describe_property"
        | "read_property_page"
        | "head_text_file" => matches!(
            verb,
            "Consultando"
                | "Buscando"
                | "Detalhando"
                | "Listando"
                | "Inspecionando"
                | "Lendo"
                | "Localizando"
                | "Pesquisando"
                | "Verificando"
                | "Conferindo"
                | "Analisando"
                | "Comparando"
        ),
        _ => true,
    };
    matches_action.then_some(label)
}

#[cfg(test)]
mod tests {
    use super::super::cancellation::AiCancellationState;
    use super::*;

    #[test]
    fn public_purpose_only_from_the_current_request_or_declared_deliverable() {
        assert_eq!(
            requested("Como está o andamento das vagas de emprego que aplicamos?"),
            Some(Purpose::ApplicationsStatus)
        );
        assert_eq!(
            delegated("Produzir uma análise\n\nExpected result\nResumo de candidaturas por status"),
            Some(Purpose::ApplicationsStatus)
        );
        assert_eq!(delegated("Sem objetivo explícito"), None);
        assert_eq!(
            requested("Revise o escopo do projeto teste"),
            Some(Purpose::ScopeReview)
        );
        for text in [
            "Oi",
            "Tudo bem?",
            "Não buscar andamento de candidaturas",
            "<think>privado</think>",
            "Status pessoal",
            "Crie um registro",
        ] {
            assert_eq!(requested(text), None);
        }
        assert_eq!(action("search", "Criar registros"), None);
        assert_eq!(
            action("search", "Buscar candidaturas recentes").as_deref(),
            Some("Buscando candidaturas recentes")
        );
        assert_eq!(action("search", "Buscar cliente particular"), None);
        let result = |error| ContentBlock::ToolResult {
            tool_use_id: "1".into(),
            content: "não revelar".into(),
            is_error: error,
            duration_ms: None,
        };
        assert_eq!(
            for_step(&[result(Some(false))]),
            Some(Purpose::ReviewResults)
        );
        assert_eq!(for_step(&[result(None)]), None);
        assert_eq!(for_step(&[result(Some(true))]), Some(Purpose::ReviewError));
    }

    #[test]
    fn retry_reopen_action_and_cancel_never_leak_the_request_or_reset_the_clock() {
        let state = AiCancellationState::new();
        for _ in 0..2 {
            let _live = state.begin("fixture");
            let request = [ContentBlock::Text {
                text: "Verificar andamento de candidaturas de pessoa@exemplo.invalid".into(),
            }];
            let first = state
                .generation("fixture", "thinking", for_step(&request))
                .unwrap();
            assert_eq!(first["intent"], "applicationsStatus");
            assert!(!first.to_string().contains("exemplo"));
            assert_eq!(state.current_activity("fixture"), Some(first.clone()));
            for (name, caption) in [
                ("search", "Buscar candidaturas recentes"),
                ("describe_individual", "Ler registros"),
            ] {
                let actual = state
                    .activity("fixture", "tool", name, Some(caption), None)
                    .unwrap();
                assert!(actual["intent"].is_null());
                assert!(actual["actionLabel"].is_string());
                let review = state
                    .generation("fixture", "typing", Some(Purpose::ReviewResults))
                    .unwrap();
                assert_eq!(review["startedAt"], first["startedAt"]);
                assert!(review["actionLabel"].is_null());
                assert_eq!(state.current_activity("fixture"), Some(review));
            }
            state.cancel("fixture");
            assert!(state
                .generation("fixture", "thinking", Some(Purpose::Report))
                .is_none());
            assert!(state.current_activity("fixture").is_none());
        }
    }
}
