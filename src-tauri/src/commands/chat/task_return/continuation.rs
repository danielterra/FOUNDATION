// @story foundation:UserStory_1798410400966
// @ac foundation:AcceptanceCriterion_1798601004089
// @ac foundation:AcceptanceCriterion_1798601004112
//! The originating human revision, not the wording or tool-call id, owns
//! the corrective stage and the one possible resumption.
use super::super::{delegation_routing, recovery};
use super::*;
use crate::ai::tool_scope::{load_scope, Scope};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stage {
    root: String,
    pub(super) root_run: i64,
    root_result: i64,
    root_status: String,
    parent: String,
    parent_run: i64,
    original_unexecuted: bool,
    stopped: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Context {
    pub origin: focus::DelegationOrigin,
    pub root: String,
    pub instruction: String,
    pub initial_agent: String,
    pub specialist: String,
    pub objective: Option<String>,
    pub previous: Option<String>,
    pub scope: Scope,
    pub current_topic: bool,
    pub active: Vec<String>,
    pub resume: bool,
    pub next_stage: Option<Stage>,
    pub recipients: BTreeSet<String>,
}

fn description(conn: &Connection, task: &str) -> Result<String, String> {
    owl::get_literal_property(conn, task, "rdfs:comment")
        .map_err(|e| e.to_string())
        .map(Option::unwrap_or_default)
}

impl Context {
    pub(super) fn load(
        conn: &Connection,
        state: &focus::FocusState,
        conv: &str,
        task: &str,
        p: &Pending,
    ) -> Result<Self, String> {
        let origin = state.delegation_origins[task].clone();
        let mut active = vec![];
        let mut previous = None;
        let source = state.return_stages.get(task);
        let root = source.map_or(task, |s| s.root.as_str());
        let has_other_stage = state.return_stages.iter().any(|(id, s)| {
            id != task && (s.root == root || state.delegation_origins.get(id) == Some(&origin))
        });
        for (id, o) in &state.delegation_origins {
            if o != &origin || id == task {
                continue;
            }
            if state
                .return_stages
                .get(id)
                .is_some_and(|s| s.parent == task && s.parent_run == p.run)
            {
                previous = Some(id.clone());
            }
            if matches!(
                iri(conn, id, "foundation:hasStatus")?.as_deref(),
                Some("foundation:InProgress" | "foundation:Pending")
            ) {
                active.push(id.clone());
            }
        }
        let objective = iri(conn, task, "foundation:taskObjective")?;
        let initial_agent = iri(conn, root, "foundation:assignee")?.unwrap_or_default();
        let specialist = iri(conn, task, "foundation:assignee")?.unwrap_or_default();
        let instruction = description(conn, root)?;
        let current_topic = recovery::human_message_at(conn, conv, state, 0)?.as_deref()
            == Some(&origin.user_message);
        let root_run = source.map_or(p.run, |s| s.root_run);
        let root_result = source.map_or(p.result_tx, |s| s.root_result);
        let root_status = source.map_or(&p.status, |s| &s.root_status);
        let scope = load_scope(conn, &p.agent)?;
        let resume = source.is_some();
        let mut recipients = BTreeSet::new();
        let mut next_stage = None;
        let no_effect = p.effects.as_ref().is_some_and(evidence::Effects::no_effect);
        let safe_effects = p
            .effects
            .as_ref()
            .is_some_and(|e| !e.uncertain() && (no_effect || !e.targets.is_empty()));
        let stage_open = match source {
            None => safe_effects,
            Some(s) => {
                !s.stopped
                    && s.parent == s.root
                    && s.original_unexecuted
                    && safe_effects
                    && p.status == "foundation:Completed"
            }
        };
        if stage_open
            && !p.stopped
            && current_topic
            && !has_other_stage
            && active.is_empty()
            && previous.is_none()
            && scope.chat_allows("delegate_task")
            && !instruction.trim().is_empty()
            && origin
                .content_blocks
                .iter()
                .all(|id| owl::is_instance_of(conn, id, "anthropic:TextBlock"))
            && state.delegation_origins.get(root) == Some(&origin)
            && state.matches_delegation(root, objective.as_deref(), &initial_agent)
            && iri(conn, root, "foundation:taskObjective")? == objective
            && iri(conn, root, "foundation:delegatedFromConversation")?.as_deref() == Some(conv)
            && iri(conn, root, "foundation:hasStatus")?.as_ref() == Some(root_status)
            && version(conn, root, "foundation:result")? == root_result
            && version(conn, root, "foundation:startedAt")? <= root_run
            && version(conn, root, "rdfs:comment")? <= root_run
            && !state.is_quarantined(&origin.user_message)
            && !state.is_task_receipt(&origin.user_message)
            && !state
                .task_receipts
                .keys()
                .any(|k| serde_json::from_str::<(String, i64)>(k).is_ok_and(|(id, _)| id == task))
            && iri(conn, &p.agent, "foundation:hasStatus")?.as_deref()
                == Some("foundation:Status_1773183515321")
        {
            if resume {
                recipients.insert(initial_agent.clone());
            } else {
                // Only a rejected, demonstrably read-only run can have its
                // own specialist finish a distinct gap. A failed or rolled
                // back write is not a read-only run.
                let read_only = p.status == "foundation:Rejected"
                    && p.effects
                        .as_ref()
                        .is_some_and(evidence::Effects::only_reads)
                    && p.unreported_reads
                        .as_ref()
                        .is_none_or(|ids| !ids.is_empty());
                for r in delegation_routing::configured_routes(conn, &p.agent) {
                    if r.agent_iri != p.agent
                        && (r.agent_iri != initial_agent || read_only)
                        && !state.delegation_origins.iter().any(|(id, o)| {
                            id != task
                                && o == &origin
                                && state.delegation_specialists.get(id) == Some(&r.agent_iri)
                        })
                        && iri(conn, &r.agent_iri, "foundation:hasStatus")?.as_deref()
                            == Some("foundation:Status_1773183515321")
                    {
                        recipients.insert(r.agent_iri);
                    }
                }
            }
            if !recipients.is_empty() {
                next_stage = Some(Stage {
                    root: root.into(),
                    root_run,
                    root_result,
                    root_status: root_status.clone(),
                    parent: task.into(),
                    parent_run: p.run,
                    original_unexecuted: no_effect,
                    stopped: false,
                });
            }
        }
        Ok(Self {
            origin,
            root: root.to_owned(),
            instruction,
            initial_agent,
            specialist,
            objective,
            previous,
            scope,
            current_topic,
            active,
            resume,
            next_stage,
            recipients,
        })
    }
}

impl Job {
    pub(super) fn unchanged(&self, db: &Connection) -> Result<(), String> {
        let s = focus::load(db, &self.conversation)?;
        if !valid(db, &self.conversation, &s, &self.task, &self.pending)?
            || !crate::core_ontology::conversation::is_active_conversation(db, &self.conversation)
            || request_text(db, &s, &self.conversation, &self.task, self.pending.run)?
                != self.question
            || Context::load(db, &s, &self.conversation, &self.task, &self.pending)? != self.context
        {
            return Err("The authorization, scope or task state changed.".into());
        }
        Ok(())
    }

    pub(crate) fn authorize_stage(
        &self,
        db: &Connection,
        agent: &str,
        objective: Option<&str>,
        checked: &BTreeMap<String, i64>,
    ) -> Result<Stage, String> {
        self.unchanged(db)?;
        let stage = self
            .context
            .next_stage
            .as_ref()
            .ok_or("No authorized continuation is available.")?;
        if self.pending.stopped
            || self.question.is_none()
            || !matches!(
                self.pending.status.as_str(),
                "foundation:Completed" | "foundation:Rejected"
            )
            || !self.context.recipients.contains(agent)
            || objective != self.context.objective.as_deref()
        {
            return Err("Unverified continuation target.".into());
        }
        let effects = self.pending.effects.as_ref().ok_or("Unverified effects.")?;
        // A prior tool's success bit is insufficient. Require a current read
        // of each impacted entity. For read-only corrections the assertion
        // must be tied to an entity identified by this specialist, not just
        // any successful lookup, the receipt or the original task.
        let rechecked = |id: &str| {
            checked.get(id).is_some_and(|tx| {
                crate::eavto::query::entity_last_tx(db, id)
                    .is_ok_and(|v| v.is_some_and(|last| last <= *tx))
                    && iri(db, id, "rdf:type").is_ok_and(|v| v.is_some())
            })
        };
        if !effects.targets.iter().all(|id| rechecked(id)) {
            return Err("Check the latest state of every affected entity.".into());
        }
        let own_gap = !self.context.resume && agent == self.context.initial_agent;
        if (self.context.resume || own_gap)
            && !checked.keys().any(|id| {
                id != &self.task
                    && id != &stage.root
                    && match &self.pending.unreported_reads {
                        Some(ids) => own_gap && ids.contains(id),
                        None => {
                            effects.targets.contains(id)
                                || mentioned_iris(&self.report).any(|s| s == id)
                        }
                    }
                    && rechecked(id)
            })
        {
            return Err("Verify the corrected prerequisite before resuming.".into());
        }
        let mut next = stage.clone();
        if own_gap {
            // This is the final, narrowly scoped stage, never a correction
            // followed by another execution of the original assignment.
            next.original_unexecuted = false;
        }
        Ok(next)
    }
    pub(crate) fn human(&self) -> &str {
        &self.context.origin.user_message
    }

    // Cancellation must also survive a crash before the final chat write.
    // Do not undo an already committed dispatch or lose its task reference.
    pub(super) async fn stop(&mut self, ex: &DbExecutor) -> Result<(), String> {
        let item = self.clone();
        ex.write(move |conn| {
            owl::with_transaction(conn, |db| {
                let mut state = focus::load(db, &item.conversation)?;
                if state.pending_returns.get(&item.task) == Some(&item.pending) {
                    if let Some(p) = state.pending_returns.get_mut(&item.task) {
                        p.stopped = true;
                    }
                    for stage in state
                        .return_stages
                        .values_mut()
                        .filter(|s| s.from_attempt(&item))
                    {
                        stage.stopped = true;
                    }
                    focus::save(db, &item.conversation, &state)?;
                }
                Ok(String::new())
            })
        })
        .await?;
        self.pending.stopped = true;
        Ok(())
    }
}

impl Stage {
    pub(super) fn from_attempt(&self, job: &Job) -> bool {
        self.parent == job.task && self.parent_run == job.pending.run
    }
}
