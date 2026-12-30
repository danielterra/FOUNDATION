// @bug foundation:Bug_1798643381066
// @ac foundation:AcceptanceCriterion_1798643381157
//! Track a continuation the assignee actually opened on its own saved result.
//! A list preview, a search cursor or omitted metadata alone is never an obligation.
use super::{Assignment, ReportStatus, ToolDefinition, ToolResult};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Reads {
    sources: BTreeMap<String, Source>,
}

struct Source {
    chars: u64,
    count: usize,
    remaining: BTreeSet<String>,
    fields: BTreeSet<String>,
    // None until the agent explicitly starts paging this result.
    cursor: Option<Cursor>,
}

struct Cursor {
    size: u64,
    next: u64,
    last: u64,
    review: Review,
}

#[derive(Clone, Copy, PartialEq)]
enum Review {
    Optional,
    Pending,
    Reminded,
    Stalled,
    Unavailable,
}

impl Review {
    fn after_progress(self) -> Self {
        if self == Self::Optional {
            self
        } else {
            Self::Pending
        }
    }
}

fn iris(args: &Value) -> BTreeSet<String> {
    args.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Assignment {
    pub(crate) fn has_open_page(&self) -> bool {
        self.reads.sources.values().any(|s| s.cursor.is_some())
    }

    /// Only the rows still available in the admitted provider request count.
    pub(crate) fn delivered_projection(&mut self, input: &Value, result: &ToolResult) {
        self.reads.observe("describe_individual", input, result);
    }

    /// Only a successful, uniquely correlated projected read saved by this loop
    /// can create a source. Do not keep another copy of its payload.
    pub(crate) fn remember_read(&mut self, block: &str, args: &Value, chars: u64) {
        let remaining = iris(&args["iris"]);
        let fields = iris(&args["property_iris"]);
        if remaining.is_empty() || fields.is_empty() || block.is_empty() {
            return;
        }
        self.reads
            .sources
            .entry(block.to_owned())
            .or_insert(Source {
                chars,
                count: remaining.len(),
                remaining,
                fields,
                cursor: None,
            });
    }
}

impl Reads {
    pub(super) fn observe(&mut self, name: &str, args: &Value, outcome: &ToolResult) {
        if self.sources.is_empty() {
            return;
        }
        if name == "describe_individual" && outcome.success {
            let ids = crate::commands::chat::task_return::exact_iris(name, args, outcome);
            let requested = iris(&args["iris"]);
            let fields = iris(&args["property_iris"]);
            // A smaller verified projection of the missing rows is an alternative
            // to joining JSON fragments. A pilot elsewhere is not coverage.
            self.sources.retain(|_, src| {
                if let Some(cursor) = &mut src.cursor {
                    if !ids.is_empty()
                        && ids == requested
                        && ids.len() < src.count
                        && src.fields.is_subset(&fields)
                        && ids.is_subset(&src.remaining)
                        && args["include_metadata"] != true
                    {
                        src.remaining.retain(|id| !ids.contains(id));
                        if cursor.review != Review::Unavailable {
                            cursor.review = cursor.review.after_progress();
                        }
                    }
                }
                !src.remaining.is_empty()
            });
            return;
        }
        if name != "read_property_page" || args["property_iri"] != "anthropic:resultContent" {
            return;
        }
        let paging = &args["paging"];
        if paging["mode"] != "legacy" || paging["value_index"].as_u64().unwrap_or(0) != 0 {
            return;
        }
        let Some(block) = args["individual_iri"].as_str() else {
            return;
        };
        let Some(src) = self.sources.get_mut(block) else {
            return;
        };
        let size = paging["page_size"].as_u64().unwrap_or(2000);
        let page = paging["page"].as_u64().unwrap_or(1);
        if !(1..=2000).contains(&size)
            || page != src.cursor.as_ref().map_or(1, |c| c.next)
            || src.cursor.as_ref().is_some_and(|c| c.size != size)
        {
            return;
        }
        let last = src.chars.div_ceil(size);
        let ok = outcome.success
            && outcome.error.is_none()
            && outcome.result.as_ref().is_some_and(|v| {
                v["page"] == page
                    && v["total_pages"] == last
                    && v["total_chars"] == src.chars
                    && v["has_next_page"] == (page < last)
                    && v["value"].is_string()
            });
        // A refused, unavailable or changed reference is a real obstacle.
        // Never urge a blind retry or invent a continuation.
        if !ok {
            if let Some(c) = &mut src.cursor {
                c.review = Review::Unavailable;
            }
        } else if page >= last {
            self.sources.remove(block);
        } else {
            let review = src
                .cursor
                .as_ref()
                .map_or(Review::Optional, |c| c.review.after_progress());
            src.cursor = Some(Cursor {
                size,
                next: page + 1,
                last,
                review,
            });
        }
    }

    pub(super) fn review(
        &mut self,
        tools: &[ToolDefinition],
        status: &ReportStatus,
        can_continue: bool,
    ) -> Result<Option<String>, String> {
        // An optional cursor must never hide an unresolved, previously
        // challenged result, regardless of the order of the block IRIs.
        let complete = matches!(status, ReportStatus::Completed);
        let Some((block, src)) = self
            .sources
            .iter_mut()
            .filter(|(_, src)| {
                src.cursor
                    .as_ref()
                    .is_some_and(|c| !complete || c.review != Review::Optional)
            })
            .min_by_key(|(_, src)| match src.cursor.as_ref().map(|c| c.review) {
                Some(Review::Pending | Review::Reminded) => 0,
                Some(Review::Optional) => 1,
                _ => 2,
            })
        else {
            return Ok(None);
        };
        let c = src.cursor.as_mut().unwrap();
        let available = tools.iter().any(|t| t.name == "read_property_page");
        if !available || !can_continue || matches!(c.review, Review::Stalled | Review::Unavailable)
        {
            let note=format!("A leitura do resultado parou na página {} de {}. A cobertura das demais páginas não foi verificada.",c.next-1,c.last);
            return if matches!(status, ReportStatus::Completed) {
                Err(note)
            } else {
                Ok(Some(note))
            };
        }
        let args = json!({"individual_iri":block,"property_iri":"anthropic:resultContent",
            "paging":{"mode":"legacy","value_index":0,"page":c.next,"page_size":c.size}});
        let mut tip=format!("No report was saved. You read {}/{} pages of a saved result. A large result is not a tool failure. Continue the needed data with read_property_page {args}. Keep the page size. Do not repeat the large call, inspect only the pilot, or replay effects. ",c.next-1,c.last);
        if src.count > 1 && tools.iter().any(|t| t.name == "describe_individual") {
            let example = json!({"iris":src.remaining.iter().take(3.min(src.count-1)).collect::<Vec<_>>(),
                "property_iris":src.fields.iter().take(12).collect::<Vec<_>>(),"include_metadata":false});
            if example.to_string().len() <= 1500 && src.fields.len() <= 12 {
                tip.push_str(&format!("Or work in small, non-overlapping projections starting with describe_individual {example}. Keep all required fields. "));
            }
        }
        tip.push_str("Process and check each authorized group as you go. If this data is unnecessary or unavailable, identify the actual constraint, checks and exact remaining scope. Never infer missing facts.");
        c.review = if c.review == Review::Reminded {
            Review::Stalled
        } else {
            Review::Reminded
        };
        Err(tip)
    }
}
