extern crate llama_cpp_sys_2 as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::NonNull;

unsafe extern "C" {
    fn foundation_chat_profile_create(source: *const c_char, bos: *const c_char, eos: *const c_char) -> *mut c_void;
    fn foundation_chat_profile_free(profile: *mut c_void);
    fn foundation_chat_string_free(text: *mut c_char);
    fn foundation_chat_render(profile: *mut c_void, specification: *const c_char) -> *mut c_char;
    fn foundation_chat_parse(frame: *const c_char, output: *const c_char, partial: bool) -> *mut c_char;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFamily {
    Gemma4,
    Qwen35,
    Qwen4,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProfileIdentity {
    pub family: ModelFamily,
    pub revision: u32,
    pub template_sha256: String,
    pub bos: String,
    pub eos: String,
}

impl ProfileIdentity {
    pub fn choice(architecture: &str, template: &str, bos: &str, eos: &str) -> Result<Self, String> {
        let family = match architecture {
            "gemma4" if template.contains("<|tool_call>") && eos == "<turn|>" => ModelFamily::Gemma4,
            "qwen35" if template.contains("<function=") && eos == "<|im_end|>" => ModelFamily::Qwen35,
            "qwen4exp" if template.contains("<function=")
                && template.contains("preserve_thinking") && eos == "<|im_end|>" => ModelFamily::Qwen4,
            _ => return Err("Unsupported local chat protocol or model token configuration".into()),
        };
        Ok(Self {
            family,
            revision: 1,
            template_sha256: hex::encode(Sha256::digest(template.as_bytes())),
            bos: bos.into(),
            eos: eos.into(),
        })
    }

    pub fn cache_identity(&self, model_id: &str, thinking: bool, tools: &[Tool]) -> Result<String, String> {
        let bytes = serde_json::to_vec(&(self, model_id, thinking, tools)).map_err(|e| e.to_string())?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System { content: String },
    User { content: String },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<PendingCall>,
    },
    Tool { tool_call_id: String, name: String, content: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingCall {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    function: FunctionCall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FunctionCall {
    name: String,
    arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tool {
    #[serde(rename = "type")]
    kind: String,
    function: Function,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Function {
    name: String,
    description: String,
    parameters: Value,
}

impl Tool {
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn parameters(&self) -> &Value { &self.function.parameters }

    pub(super) fn accepts(&self, name: &str, arguments: &Value) -> bool {
        self.function.name == name
            && self.function.parameters.get("required").and_then(Value::as_array)
                .into_iter().flatten().all(|field| {
                    field.as_str().is_some_and(|key| {
                        arguments.get(key).is_some()
                            || crate::commands::chat::loop_tools::accepts_omitted_argument(
                                name, key, arguments,
                            )
                    })
                })
    }

    pub fn new(name: &str, description: &str, parameters: Value) -> Self {
        Self { kind: "function".into(), function: Function { name: name.into(), description: description.into(), parameters } }
    }
}

#[derive(Debug, Deserialize)]
pub struct Rendered {
    pub prompt: String,
    format: u8,
    generation_prompt: String,
    parser: String,
    pub grammar: String,
    pub grammar_lazy: bool,
    pub grammar_triggers: Vec<Value>,
    pub additional_stops: Vec<String>,
    pub preserved_tokens: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct UntrustedOutput {
    content: String,
    reasoning: String,
    tool_calls: Vec<UntrustedCall>,
}

#[derive(Debug, Deserialize)]
struct UntrustedCall {
    name: String,
    arguments: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Output {
    pub content: String,
    pub reasoning: Option<String>,
    pub calls: Vec<Call>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub name: String,
    pub arguments: Value,
}

impl Call {
    pub fn correlate(self, id: String) -> PendingCall {
        PendingCall {
            id, kind: "function".into(),
            function: FunctionCall { name: self.name, arguments: self.arguments.to_string() },
        }
    }
}

struct NativeString(NonNull<c_char>);

impl NativeString {
    fn decode<T: for<'de> Deserialize<'de>>(ptr: *mut c_char) -> Result<T, String> {
        let output = Self(NonNull::new(ptr).ok_or("Local profile could not process the chat frame")?);
        // SAFETY: Native code produced an owned, NUL-terminated allocation.
        let bytes = unsafe { CStr::from_ptr(output.0.as_ptr()) }.to_bytes();
        serde_json::from_slice(bytes).map_err(|_| "Native chat profile returned an invalid frame".into())
    }
}

impl Drop for NativeString {
    fn drop(&mut self) {
        // SAFETY: This is the single owner of the matching native allocation.
        unsafe { foundation_chat_string_free(self.0.as_ptr()) };
    }
}

pub struct NativeProfile {
    pub identity: ProfileIdentity,
    handle: NonNull<c_void>,
}

fn c_string(text: &str) -> Result<CString, String> {
    CString::new(text).map_err(|_| "Local chat protocol strings cannot contain NUL".into())
}

impl NativeProfile {
    pub fn create(architecture: &str, template: &str, bos: &str, eos: &str) -> Result<Self, String> {
        let identity = ProfileIdentity::choice(architecture, template, bos, eos)?;
        let (template, bos, eos) = (c_string(template)?, c_string(bos)?, c_string(eos)?);
        // SAFETY: Each input is a live NUL-terminated string, copied by the bridge.
        let profile = unsafe { foundation_chat_profile_create(template.as_ptr(), bos.as_ptr(), eos.as_ptr()) };
        let handle = NonNull::new(profile).ok_or("Local profile could not compile the GGUF template")?;
        Ok(Self { identity, handle })
    }

    pub fn render(&mut self, messages: &[Message], tools: &[Tool], thinking: bool) -> Result<Rendered, String> {
        self.render_with_effort(messages, tools, thinking, None)
    }

    pub fn render_with_effort(
        &mut self,
        messages: &[Message],
        tools: &[Tool],
        thinking: bool,
        effort: Option<&str>,
    ) -> Result<Rendered, String> {
        if effort.is_some_and(|effort| {
            self.identity.family != ModelFamily::Qwen4 || match effort {
                "off" => thinking,
                "low" | "high" | "xhigh" => !thinking,
                _ => true,
            }
        }) {
            return Err("The reasoning effort does not match this local chat profile.".into());
        }
        validate_history(messages)?;
        let mut frame = serde_json::json!({
            "messages":messages, "tools":tools, "thinking":thinking, "reasoning_effort":effort
        });
        if self.identity.family == ModelFamily::Gemma4 {
            gemma_paging(&mut frame["tools"]);
        }
        let input = c_string(&frame.to_string())?;
        // SAFETY: The handle is owned by this profile and used synchronously and exclusively.
        NativeString::decode(unsafe { foundation_chat_render(self.handle.as_ptr(), input.as_ptr()) })
    }

    pub fn finish(
        &self,
        frame: &Rendered,
        raw: &str,
        complete: bool,
        tools: &[Tool],
        validated: impl Fn(&str, &Value) -> bool,
    ) -> Result<Output, String> {
        if !complete {
            return Err("Local generation stopped before the chat frame completed".into());
        }
        let parsed = self.parse(frame, raw, false)?;
        let allowed = tools.iter().map(|tool| tool.function.name.as_str()).collect::<BTreeSet<_>>();
        let calls = parsed.tool_calls.into_iter().map(|call| {
            if !allowed.contains(call.name.as_str()) {
                return Err("Local model requested a tool outside its enabled catalogue".into());
            }
            let arguments: Value = serde_json::from_str(&call.arguments)
                .map_err(|_| "Local model returned invalid JSON tool arguments")?;
            if !arguments.is_object() || !validated(&call.name, &arguments) {
                return Err("Local model returned arguments rejected by the tool contract".into());
            }
            Ok(Call { name: call.name, arguments })
        }).collect::<Result<Vec<_>, String>>()?;
        if contains_protocol_marker(&parsed.content) {
            return Err("Local model returned an unexpected control marker in public text".into());
        }
        let reasoning = (!parsed.reasoning.trim().is_empty()).then_some(parsed.reasoning);
        Ok(Output { content: parsed.content, reasoning, calls })
    }

    pub fn preview(&self, frame: &Rendered, raw: &str) -> Option<String> {
        let parsed = self.parse(frame, raw, true).ok()?;
        if contains_protocol_marker(&parsed.content) {
            return None;
        }
        let stable = parsed.content.char_indices().rev().find_map(|(index, character)| {
            (character == '<' && CONTROL_MARKERS.iter().any(|marker| marker.starts_with(&parsed.content[index..]))).then_some(index)
        }).unwrap_or(parsed.content.len());
        (stable > 0).then(|| parsed.content[..stable].to_owned())
    }

    fn parse(&self, frame: &Rendered, raw: &str, partial: bool) -> Result<UntrustedOutput, String> {
        let frame = c_string(&serde_json::json!({
            "format":frame.format,"generation_prompt":frame.generation_prompt,"parser":frame.parser
        }).to_string())?;
        let raw = c_string(raw)?;
        // SAFETY: Both inputs are live NUL-terminated strings; the C ABI owns the result.
        NativeString::decode(unsafe { foundation_chat_parse(frame.as_ptr(), raw.as_ptr(), partial) })
    }
}

impl Drop for NativeProfile {
    fn drop(&mut self) {
        // SAFETY: This is the single owner of the matching native profile handle.
        unsafe { foundation_chat_profile_free(self.handle.as_ptr()) };
    }
}

const CONTROL_MARKERS: &[&str] = &[
    "<|", "<turn|>", "<channel|>", "<tool_call|>", "<tool_response|>",
    "<tool_call>", "</tool_call>", "<tool_response>", "</tool_response>",
    "<function=", "</function>", "<parameter=", "</parameter>",
    "<think>", "</think>", "<bos>", "<eos>",
];

pub(super) fn escape_content(text: &str) -> String {
    let mut value = text.to_owned();
    for marker in CONTROL_MARKERS {
        if value.contains(marker) {
            value = value.replace(marker, &format!("\\u003c{}", &marker[1..]));
        }
    }
    value
}

fn contains_protocol_marker(text: &str) -> bool {
    CONTROL_MARKERS.iter().any(|marker| text.contains(marker))
}

fn validate_history(messages: &[Message]) -> Result<(), String> {
    let mut pending: BTreeMap<&str, &str> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for message in messages {
        match message {
            Message::System { content } | Message::User { content } => {
                if contains_protocol_marker(content) || !pending.is_empty() {
                    return Err("A local message contains a control marker or interrupts a tool exchange".into());
                }
            }
            Message::Assistant { content, reasoning_content, tool_calls } => {
                if contains_protocol_marker(content) || reasoning_content.as_deref().is_some_and(contains_protocol_marker) || !pending.is_empty() {
                    return Err("An assistant message contains a control marker or interrupts a tool exchange".into());
                }
                for call in tool_calls {
                    if call.kind != "function" || call.id.is_empty() || !seen.insert(call.id.as_str()) || contains_protocol_marker(&call.function.arguments) {
                        return Err("Invalid or duplicate local tool correlation ID or control marker".into());
                    }
                    pending.insert(&call.id, &call.function.name);
                }
            }
            Message::Tool { tool_call_id, name, content } => {
                if pending.remove(tool_call_id.as_str()) != Some(name.as_str()) || contains_protocol_marker(content) {
                    return Err("Tool result does not match its original call or contains a control marker".into());
                }
            }
        }
    }
    if !pending.is_empty() {
        return Err("Local history contains an unfinished tool exchange".into());
    }
    Ok(())
}

// @solution foundation:Solution_1798562175571
// Gemma's native template reads type/properties but drops nested anyOf.
// Project only this declaration. Validation stays in the common read path.
fn gemma_paging(tools: &mut Value) {
    let Some(paging) = tools
        .as_array_mut()
        .and_then(|tools| {
            tools
                .iter_mut()
                .find(|t| t["function"]["name"] == "read_property_page")
        })
        .and_then(|t| t.pointer_mut("/function/parameters/properties/paging"))
    else {
        return;
    };
    let Some(branches) = paging["anyOf"].as_array() else {
        return;
    };
    let mut fields = serde_json::Map::new();
    let mut modes = Vec::new();
    for branch in branches {
        let Some(properties) = branch["properties"].as_object() else {
            return;
        };
        let Some(mode) = properties
            .get("mode")
            .and_then(|m| m.pointer("/enum/0"))
            .and_then(Value::as_str)
        else {
            return;
        };
        modes.push(mode.to_owned());
        for (key, spec) in properties {
            if key != "mode" {
                fields.insert(key.clone(), spec.clone());
            }
        }
    }
    fields.insert(
        "mode".into(),
        serde_json::json!({"type":"string", "enum":modes}),
    );
    *paging = serde_json::json!({
        "type":"object", "required":["mode"], "additionalProperties":false,
        "description":"Use only fields for the selected mode. list requires cursor. text requires text_ref and allows start_line, end_line, find and page. legacy allows page, page_size and value_index.",
        "properties":fields
    });
    gemma_nullable_types(paging);
}

fn gemma_nullable_types(schema: &mut Value) {
    if let Some(types) = schema["type"].as_array() {
        if types.len() == 2 && types[1] == "null" {
            schema["type"] = types[0].clone();
            schema["nullable"] = Value::Bool(true);
        }
    }
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for field in props.values_mut() {
            gemma_nullable_types(field);
        }
    }
}

// @solution foundation:Solution_1798562175571
#[test]
fn gemma_paging_projects_the_same_modes_without_flattening_the_call() {
    let registered = crate::commands::chat::loop_tools::build_conversation_tools();
    let mut wire = serde_json::json!(registered
        .iter()
        .filter(|t| matches!(
            t.name.as_str(),
            "read_property_page" | "describe_individual"
        ))
        .map(|t| Tool::new(&t.name, &t.description, t.input_schema.clone()))
        .collect::<Vec<_>>());
    let before = wire.clone();
    gemma_paging(&mut wire);
    for (original, tool) in before
        .as_array()
        .unwrap()
        .iter()
        .zip(wire.as_array().unwrap())
    {
        if original["function"]["name"] != "read_property_page" {
            assert_eq!(tool, original);
            continue;
        }
        let schema = &tool["function"]["parameters"];
        let paging = &schema["properties"]["paging"];
        assert_eq!(
            schema["required"],
            original["function"]["parameters"]["required"]
        );
        assert_eq!(schema["additionalProperties"], false);
        assert!(paging.get("anyOf").is_none());
        assert_eq!(paging["type"], "object");
        assert_eq!(paging["required"], serde_json::json!(["mode"]));
        let fields = &paging["properties"];
        assert_eq!(
            fields["mode"]["enum"],
            serde_json::json!(["list", "text", "legacy"])
        );
        assert_eq!(fields["page_size"]["maximum"], 2000);
        assert_eq!(fields["find"]["type"], "string");
        assert_eq!(fields["cursor"]["properties"]["language"]["nullable"], true);
    }
}
