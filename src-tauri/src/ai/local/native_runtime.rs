use super::native_chat::{Message, NativeProfile, Output, Rendered, Tool};
use super::{context_window, result_projection, InferenceOptions, LocalHistory, LocalModelDescriptor};
use crate::ai::{ChatMessage, GenerateRequest};
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::sampling::LlamaSampler;

pub(super) fn load_profile(model: &LlamaModel) -> Result<NativeProfile, String> {
    let architecture = model.meta_val_str("general.architecture")
        .map_err(|_| "The GGUF has no readable native chat architecture.")?;
    let template = model.chat_template(None)
        .map_err(|_| "The GGUF has no native chat template.")?;
    let template = template.as_c_str().to_str()
        .map_err(|_| "The native chat template is not UTF-8.")?;
    let vocab = model.vocab();
    let piece = |token| String::from_utf8(vocab.token_to_piece(token, true, None))
        .map_err(|_| "A native chat control token is not UTF-8.");
    // The Qwen templates do not insert BOS, including when the vocabulary has
    // a fallback BOS index. Gemma declares the token in the template.
    let bos = if architecture == "gemma4" { piece(vocab.bos())? } else { String::new() };
    NativeProfile::create(&architecture, template, &bos, &piece(vocab.eos())?)
}

pub(super) struct Exchange {
    pub tools: Vec<Tool>,
    pub thinking: bool,
}

impl Exchange {
    pub fn new(request: &GenerateRequest, thinking: bool) -> Self {
        let tools = request.tools.as_deref().unwrap_or_default().iter()
            .map(|tool| Tool::new(&tool.name, &tool.description, tool.input_schema.clone()))
            .collect();
        Self { tools, thinking }
    }

    pub(super) fn render(
        &self,
        profile: &mut NativeProfile,
        history: &LocalHistory,
        window: context_window::Window,
        board: Option<(&[String], &[String])>,
    ) -> Result<Rendered, String> {
        let mut system = history.system.clone().unwrap_or_default();
        let summary_text = window.summary.then(|| history.summary.as_ref())
            .flatten().map(|message| super::extract_text_content(&message.content));
        if let Some(summary) = summary_text.filter(|value| !value.is_empty()) {
            system.push_str("\n\n[Conversation summary]\n");
            system.push_str(&summary);
        }
        let mut turns = history.turns[window.start..].iter()
            .flatten().cloned().collect::<Vec<ChatMessage>>();
        if let Some((headers, facts)) = board {
            if let Some(message) = turns.iter_mut().rfind(|message| {
                message.role == "user" && matches!(message.content, super::MessageContent::Text(_))
            }) {
                if let super::MessageContent::Text(text) = &mut message.content {
                    super::append_blackboard_data(text, headers, facts);
                }
            }
        }
        let messages: Vec<Message> = super::structured_exchange::prepare_messages(
            (!system.is_empty()).then_some(system.as_str()), &turns, history.thinking.as_ref(),
        )?;
        let effort = (profile.identity.family == super::native_chat::ModelFamily::Qwen4)
            .then_some(if self.thinking { "low" } else { "off" });
        profile.render_with_effort(&messages, &self.tools, self.thinking, effort)
    }
}

pub(super) fn prepare(
    model: &LlamaModel,
    profile: &mut NativeProfile,
    options: &InferenceOptions<'_>,
    history: &LocalHistory,
    exchange: &Exchange,
    output_tokens: u32,
    descriptor: LocalModelDescriptor,
    budget: Option<u64>,
) -> Result<(Rendered, usize), String> {
    let projected = history.project_historical_results();
    let history_target = projected.as_ref().map(|_| context_window::HISTORY_TARGET_CONTEXT);
    let history = projected.as_ref().unwrap_or(history);
    let count = |frame: &Rendered| model.vocab().tokenize(frame.prompt.as_bytes(), false, true).len();
    let context = |tokens| super::context_for_request(
        tokens, output_tokens, model.n_ctx_train(), descriptor, budget,
    );
    let fits = |frame: &Rendered| {
        let tokens = count(frame);
        (!history.objective_budget || tokens <= crate::ai::objective_context::INPUT_TARGET)
            && context_window::within_history_target(context(tokens).ok(), history_target)
    };
    let mut render = |history: &LocalHistory| {
        let window = context_window::select_window(history.turns.len(), history.summary.is_some(), |window| {
            exchange.render(profile, history, window, None).is_ok_and(|frame| fits(&frame))
        });
        exchange.render(profile, history, window, None).map(|frame| (frame, window))
    };
    let mut reduced = None;
    let (mut frame, window) = loop {
        let candidate = reduced.as_ref().unwrap_or(history);
        let (frame, window) = render(candidate)?;
        let tokens = count(&frame);
        let overflow = output_tokens > 0
            && super::structural_context(tokens, output_tokens, model.n_ctx_train()).is_none();
        if let Some(next) = result_projection::on_overflow(overflow, || candidate.project_result()) {
            reduced = Some(next);
            continue;
        }
        context(tokens)?;
        break (frame, window);
    };
    let history = reduced.as_ref().unwrap_or(history);
    let mut selected = 0;
    if let Some(board) = options.blackboard_context {
        let (facts, headers): (Vec<_>, Vec<_>) = board.lines().map(str::trim)
            .filter(|line| !line.is_empty()).map(str::to_string).partition(|line| line.starts_with("- "));
        let latest = history.turns.last().and_then(|turn| turn.iter().rev().find_map(|message| {
            if message.role == "user" {
                if let super::MessageContent::Text(text) = &message.content {
                    return Some(text.as_str());
                }
            }
            None
        }));
        if let Some(latest) = latest {
            let facts = super::rank_context_facts(&facts, latest);
            let (mut low, mut high) = (1, facts.len());
            while low <= high {
                let size = low + (high - low) / 2;
                let candidate = exchange.render(profile, history, window, Some((&headers, &facts[..size])))?;
                if fits(&candidate) {
                    frame = candidate;
                    selected = size;
                    low = size + 1;
                } else {
                    high = size - 1;
                }
            }
        }
    }
    Ok((frame, selected))
}

pub(super) struct Stream<'a> {
    pub frame: &'a Rendered,
    pub profile: &'a NativeProfile,
    raw: String,
    emitted: String,
    observed_bytes: usize,
}

impl<'a> Stream<'a> {
    pub fn new(profile: &'a NativeProfile, frame: &'a Rendered) -> Self {
        Self { frame, profile, raw: String::new(), emitted: String::new(), observed_bytes: 0 }
    }

    /// Reads only the parser's public text. Tool calls must wait for a complete frame.
    pub fn push(&mut self, piece: &str) -> (Option<String>, bool) {
        self.raw.push_str(piece);
        let stop = self.frame.additional_stops.iter().filter(|stop| !stop.is_empty())
            .filter_map(|stop| self.raw.find(stop)).min();
        if let Some(stop) = stop {
            self.raw.truncate(stop);
            return (None, true);
        }
        if self.raw.len().saturating_sub(self.observed_bytes) < 32 {
            return (None, false);
        }
        self.observed_bytes = self.raw.len();
        let next = self.profile.preview(self.frame, self.visible_prefix());
        (next.and_then(|text| self.delta(&text)), false)
    }

    fn visible_prefix(&self) -> &str {
        let end = self.raw.char_indices().rev().find_map(|(index, _)| {
            self.frame.additional_stops.iter().any(|stop| stop.starts_with(&self.raw[index..]))
                .then_some(index)
        });
        &self.raw[..end.unwrap_or(self.raw.len())]
    }

    fn delta(&mut self, text: &str) -> Option<String> {
        let suffix = text.strip_prefix(self.emitted.as_str())?;
        if suffix.is_empty() {
            return None;
        }
        let suffix = suffix.to_owned();
        self.emitted.push_str(&suffix);
        Some(suffix)
    }

    pub fn finish(&mut self, complete: bool, exchange: &Exchange) -> Result<(Output, Option<String>), String> {
        let output = self.profile.finish(self.frame, &self.raw, complete, &exchange.tools, |name, values| {
            exchange.tools.iter().any(|tool| tool.accepts(name, values))
        })?;
        if !output.content.starts_with(&self.emitted) {
            return Err("The local parser changed text after it was streamed.".into());
        }
        let delta = self.delta(&output.content);
        Ok((output, delta))
    }
}

pub(super) fn grammar(model: &LlamaModel, frame: &Rendered) -> Result<Option<LlamaSampler>, String> {
    if frame.grammar.is_empty() {
        return Ok(None);
    }
    let sampler = if frame.grammar_lazy {
        let mut patterns = Vec::new();
        let mut tokens = Vec::new();
        for trigger in &frame.grammar_triggers {
            if let Some(pattern) = trigger.as_str() {
                patterns.push(pattern.to_owned());
            } else if let Some(token) = trigger.as_i64().and_then(|value| i32::try_from(value).ok()) {
                tokens.push(llama_cpp_2::token::LlamaToken(token));
            } else {
                return Err("Unsupported native chat grammar trigger.".into());
            }
        }
        LlamaSampler::grammar_lazy_patterns(model, &frame.grammar, "root", &patterns, &tokens)
    } else {
        LlamaSampler::grammar(model, &frame.grammar, "root")
    };
    sampler.map(Some).map_err(|e| format!("The native tool grammar could not initialize: {e}"))
}
