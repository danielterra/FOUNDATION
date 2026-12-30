//! Ephemeral Responses wire items. Never put them in a message, usage record or log.
use crate::ai::ToolCall;
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, Ordering}, Mutex};

// @ac foundation:AcceptanceCriterion_1798645833213
const MAX_ITEMS: usize = 32;
const MAX_BYTES: usize = 2 * 1024 * 1024;

struct Item {
    id: String,
    encrypted: String,
    call_id: String,
    name: String,
}

#[derive(Default)]
pub(super) struct ReasoningReplay {
    items: Mutex<Vec<Item>>,
    in_loop: AtomicBool,
}

// A model can answer with text before its required report. Keep the
// opaque items only for this loop, including reminder and empty retries.
pub(crate) struct LoopScope<'a>(&'a ReasoningReplay);
impl Drop for LoopScope<'_> {
    fn drop(&mut self) {
        self.0.clear();
        self.0.in_loop.store(false, Ordering::Release);
    }
}

fn identifier(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic()))
}

impl ReasoningReplay {
    pub(super) fn enter(&self) -> LoopScope<'_> {
        self.clear();
        self.in_loop.store(true, Ordering::Release);
        LoopScope(self)
    }
    pub(super) fn clear(&self) {
        if let Ok(mut saved) = self.items.lock() {
            saved.clear();
        }
    }

    // Both generate paths consume the same final SSE event. Never use provisional items.
    pub(super) fn capture(&self, completed: &Value, calls: &[ToolCall]) {
        let Ok(mut saved) = self.items.lock() else { return };
        if calls.is_empty() {
            if !self.in_loop.load(Ordering::Acquire) { saved.clear(); }
            return;
        }
        if completed.get("status").is_some_and(|s| s != "completed") {
            return;
        }
        let Some(output) = completed["output"].as_array() else {
            return;
        };
        // Each group of reasoning items belongs immediately before its next call.
        // A single item for parallel calls is inserted only once.
        let mut start = 0;
        for (index, call) in output.iter().enumerate() {
            if call["type"] != "function_call" {
                continue;
            }
            let preceding = &output[start..index];
            start = index + 1;
            let (Some(call_id), Some(name)) =
                (identifier(&call["call_id"]), identifier(&call["name"]))
            else {
                continue;
            };
            if !calls.iter().any(|c| c.id == call_id && c.name == name) {
                continue;
            }
            for item in preceding {
                if item["type"] != "reasoning"
                    || item.get("status").is_some_and(|s| s != "completed")
                {
                    continue;
                }
                let (Some(id), Some(encrypted)) =
                    (identifier(&item["id"]), item["encrypted_content"].as_str())
                else {
                    continue;
                };
                if encrypted.is_empty()
                    || encrypted.len() > MAX_BYTES
                    || encrypted.contains(char::is_whitespace)
                    || saved
                        .iter()
                        .any(|prior| prior.id == id || prior.encrypted == encrypted)
                {
                    continue;
                }
                if saved.len() >= MAX_ITEMS
                    || saved.iter().map(|i| i.encrypted.len()).sum::<usize>() + encrypted.len()
                        > MAX_BYTES
                {
                    // Never evict an item already included in this generation.
                    continue;
                }
                saved.push(Item {
                    id: id.into(),
                    encrypted: encrypted.into(),
                    call_id: call_id.into(),
                    name: name.into(),
                });
            }
        }
    }

    // Budgeting and compatibility retries may build the same request repeatedly.
    pub(super) fn inject(&self, input: &mut Vec<Value>, start: usize) {
        let Ok(saved) = self.items.lock() else { return };
        if saved.is_empty() {
            return;
        }
        let mut insertions = Vec::new();
        for item in saved.iter() {
            let mut matching = input
                .iter()
                .enumerate()
                .skip(start)
                .filter(|(_, v)| v["call_id"] == item.call_id);
            let (Some((index, call)), Some((_, output)), None) =
                (matching.next(), matching.next(), matching.next())
            else {
                continue;
            };
            if call["type"] != "function_call"
                || call["name"] != item.name
                || output["type"] != "function_call_output"
                || output["output"] == "Tool result unavailable (conversation was interrupted)"
                || output["output"].as_str().is_some_and(|value| {
                    value.starts_with(
                        "Tool execution was interrupted before its result could be confirmed.",
                    )
                })
            {
                continue;
            }
            // Allowlist the wire fields instead of copying summaries or raw reasoning.
            insertions.push((index, json!({
                "type":"reasoning", "id":item.id, "summary":[], "encrypted_content":item.encrypted
            })));
        }
        insertions.sort_by_key(|(index, _)| *index);
        for (index, value) in insertions.into_iter().rev() {
            input.insert(index, value);
        }
    }
}
