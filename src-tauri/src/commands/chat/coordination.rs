// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798510956797
//! Conversation-only policy. Does not grant any tool or change the external MCP catalog.
use super::delegation_routing::configured_routes;
use crate::ai::tool_scope::Scope;
use crate::commands::chat_storage::{AIConversationMessage, ContentBlock};
use crate::owl::{get_iri_property, is_instance_of, Connection};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Coordinator {
    pub instruction: String,
}

impl Coordinator {
    pub fn load(
        conn: &Connection,
        agent: &str,
        human: bool,
        scope: &Scope,
    ) -> Result<Self, String> {
        if !human || !scope.chat_allows("delegate_task") {
            return Ok(Self::default());
        }
        let mut capabilities = BTreeMap::new();
        for route in configured_routes(conn, agent) {
            let Some(label) = route.capability else {
                continue;
            };
            let id = route.agent_iri;
            if label.trim().is_empty()
                || label.len() > 96
                || label
                    .chars()
                    .any(|ch| !ch.is_alphanumeric() && !" ,-/".contains(ch))
                || id == agent
                || !is_instance_of(conn, &id, "foundation:SoftwareAgent")
                || get_iri_property(conn, &id, "foundation:hasStatus")
                    .map_err(|e| e.to_string())?
                    .as_deref()
                    != Some("foundation:Status_1773183515321")
            {
                continue;
            }
            capabilities.insert(id, label);
        }
        if capabilities.is_empty() {
            return Ok(Self::default());
        }
        let domains = serde_json::to_string(&capabilities).map_err(|e| e.to_string())?;
        let instruction = format!(concat!(
            "\n\nCoordene pelo resultado pedido. Antes de explorar, delegue trabalho amplo ao ",
            "especialista pertinente com objetivo verificado, escopo mínimo e pedido de resultado, ",
            "referências e lacunas. Se a dúvida mudar a ação, esclareça. Status, consulta pontual ",
            "(até duas buscas ou descrições projetadas) e fluxo existente autorizado ficam aqui. ",
            "Priorize objetivos com owner foundation:ThisUser quando pertinentes. ",
            "Objetivos de projeto não implicam titularidade pessoal.\nEspecialistas disponíveis {}"
        ), domains);
        Ok(Self { instruction })
    }

    // Reconstruct the same allowance after restart. The caller supplies only
    // history preceding the pending assistant batch, never the batch itself.
    pub fn for_turn(&self, history: &[AIConversationMessage]) -> TurnReads {
        if self.instruction.is_empty() {
            return TurnReads::default();
        }
        let mut reads = TurnReads {
            remaining: Some(2),
            refused: false,
        };
        for message in history.iter().rev() {
            if message.role == "user"
                && message
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { .. } | ContentBlock::Image { .. }))
            {
                break;
            }
            for block in &message.content {
                match block {
                    ContentBlock::ToolUse { name, .. }
                        if message.role == "assistant" && discovery(name) =>
                    {
                        reads.charge()
                    }
                    ContentBlock::ToolResult {
                        content,
                        is_error: Some(true),
                        ..
                    } if content == REDIRECT => reads.refused = true,
                    _ => {}
                }
            }
        }
        reads
    }
}

const REDIRECT: &str = "Consulta exploratória fora do escopo desta etapa. Use a evidência disponível, delegue a parte necessária ao especialista autorizado ou esclareça o pedido. Não repita a busca.";
fn discovery(name: &str) -> bool {
    matches!(
        name,
        "search" | "describe_class" | "describe_individual" | "describe_property"
    )
}

#[derive(Default)]
pub(super) struct TurnReads {
    remaining: Option<usize>,
    refused: bool,
}
impl TurnReads {
    fn charge(&mut self) {
        if let Some(n) = &mut self.remaining {
            *n = n.saturating_sub(1)
        }
    }
    // Keep the catalog stable for ordinary lookups. Only a refused request
    // removes discovery on the next iteration, preventing a retry loop.
    pub fn offers(&self, name: &str) -> bool {
        self.remaining.is_none() || !(name == "class_graph" || (self.refused && discovery(name)))
    }
    pub fn refusal(&mut self, name: &str, input: &Value) -> Option<&'static str> {
        let left = self.remaining?;
        if !self.offers(name) {
            return Some(REDIRECT);
        }
        if !discovery(name) {
            return None;
        }
        self.charge();
        let broad = if name == "search" {
            let filtered = input["query"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
                || input["filters"].as_array().is_some_and(|f| !f.is_empty());
            let limit = input["limit"].as_u64().unwrap_or(20);
            limit > 20
                || (!filtered
                    && (limit > 5
                        || !input["class_iri"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty())))
        } else {
            input["iris"].as_array().is_some_and(|a| a.len() > 3)
        };
        (left == 0 || broad).then_some(REDIRECT)
    }
}
