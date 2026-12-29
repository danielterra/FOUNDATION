// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798510956797
//! Conversation-only policy. Does not grant any tool or change the external MCP catalog.
use super::delegation_routing::configured_routes;
use crate::ai::tool_scope::Scope;
use crate::owl::{get_iri_property, is_instance_of, Connection};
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
            "\n\nFaça as consultas necessárias ao pedido. Delegue pesquisa ou análise complexa ",
            "quando um especialista puder realizá-la melhor. Informe escopo, referências e resultado ",
            "esperado. Se a dúvida mudar a ação, esclareça. Preserve os fluxos autorizados. ",
            "Priorize objetivos com owner foundation:ThisUser quando pertinentes. ",
            "Objetivos de projeto não implicam titularidade pessoal.\nEspecialistas disponíveis {}"
        ), domains);
        Ok(Self { instruction })
    }
}
