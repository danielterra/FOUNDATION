use chrono::NaiveDate;
use chrono::Utc;
use tauri::{AppHandle, Manager};
use tokio::runtime::Handle;

use crate::ai::functions::{
    execute_async_tool, execute_read_only_tool, execute_tool, is_async_tool, is_read_only_tool,
    ToolCall,
};
use crate::commands::log_backend;
use crate::owl::{
    get_all_property_values, get_iri_property, get_literal_property, replace_all_property_iris,
    replace_all_property_literals, DbExecutor,
};

use super::executor::{interpolate, split_iri_lines, ExecutionContext};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpToolRoute {
    Async,
    Read,
    Write,
}

fn parse_mcp_params(tool_name: &str, params_json: &str) -> Result<serde_json::Value> {
    let value: serde_json::Value = serde_json::from_str(params_json).map_err(|error| {
        let category = match error.classify() {
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "eof",
            serde_json::error::Category::Io => "io",
        };
        let error_text = error.to_string();
        let description = error_text
            .split(" at line ")
            .next()
            .filter(|description| !description.is_empty())
            .unwrap_or("invalid JSON");
        format!(
            "MCP tool '{tool_name}' parameters are not valid JSON ({category} error: {description}; line {}, column {}, {} bytes)",
            error.line(),
            error.column(),
            params_json.len()
        )
    })?;
    if !value.is_object() {
        return Err(format!(
            "MCP tool '{tool_name}' parameters must be a JSON object"
        ));
    }
    Ok(value)
}

fn mcp_error_result(error: String) -> String {
    serde_json::json!({"success": false, "result": null, "error": error}).to_string()
}

// @story foundation:UserStory_1773785324249
// @ac foundation:AcceptanceCriterion_1780672185746
// @ac foundation:AcceptanceCriterion_1780672185784
// @ac foundation:AcceptanceCriterion_1780672185819
// @ac foundation:AcceptanceCriterion_1780672185852
// @ac foundation:AcceptanceCriterion_1780672185886
fn mcp_tool_route(tool_name: &str) -> McpToolRoute {
    if is_async_tool(tool_name) {
        McpToolRoute::Async
    } else if is_read_only_tool(tool_name) {
        McpToolRoute::Read
    } else {
        McpToolRoute::Write
    }
}

pub(crate) fn rhai_sha256_hex(input: rhai::ImmutableString) -> String {
    crate::files::sha256_hex(input.as_bytes())
}

pub(crate) fn rhai_replace_text(
    input: rhai::ImmutableString,
    from: rhai::ImmutableString,
    to: rhai::ImmutableString,
) -> String {
    input.replace(from.as_str(), to.as_str())
}

pub(crate) fn rhai_normalize_money(input: rhai::ImmutableString) -> String {
    let value = input.trim().replace("R$", "").replace(' ', "");
    let normalized = if value.contains(',') {
        value.replace('.', "").replace(',', ".")
    } else {
        value
    };
    let (integer, fraction) = normalized.split_once('.').unwrap_or((&normalized, ""));
    if integer.is_empty()
        || !integer.chars().all(|ch| ch.is_ascii_digit())
        || !fraction.chars().all(|ch| ch.is_ascii_digit())
        || fraction.len() > 2
        || normalized.matches('.').count() > 1
    {
        return String::new();
    }
    let integer = integer.trim_start_matches('0');
    let integer = if integer.is_empty() { "0" } else { integer };
    let fraction = match fraction.len() {
        0 => "00".to_string(),
        1 => format!("{}0", fraction),
        _ => fraction.to_string(),
    };
    let canonical = format!("{}.{}", integer, fraction);
    if canonical.parse::<f64>().unwrap_or(0.0) <= 0.0 {
        String::new()
    } else {
        canonical
    }
}

pub(crate) fn rhai_trim_text(input: rhai::ImmutableString) -> String {
    input.trim().to_string()
}

pub(crate) fn rhai_escape_json_content(input: rhai::ImmutableString) -> String {
    let serialized = serde_json::to_string(input.as_str()).unwrap_or_else(|_| "\"\"".to_string());
    serialized
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn rhai_normalize_date(input: rhai::ImmutableString) -> String {
    let value = input.trim();
    NaiveDate::parse_from_str(value, "%d/%m/%Y")
        .or_else(|_| NaiveDate::parse_from_str(value, "%Y-%m-%d"))
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub(crate) fn rhai_c6_source_key(
    account_iri: rhai::ImmutableString,
    date: rhai::ImmutableString,
    direction: rhai::ImmutableString,
    amount: rhai::ImmutableString,
    title: rhai::ImmutableString,
    description: rhai::ImmutableString,
    ordinal: i64,
) -> String {
    let normalized_amount = normalize_source_amount(amount.as_str());
    if normalized_amount.starts_with("invalid:") {
        return String::new();
    }
    let fields = [
        normalize_source_text(account_iri.as_str()),
        normalize_source_text(date.as_str()),
        normalize_source_text(direction.as_str()),
        normalized_amount,
        normalize_source_text(title.as_str()),
        normalize_source_text(description.as_str()),
        ordinal.to_string(),
    ];
    let canonical = fields
        .iter()
        .map(|field| format!("{}:{}", field.len(), field))
        .collect::<Vec<_>>()
        .join("|");
    format!("c6:{}", crate::files::sha256_hex(canonical.as_bytes()))
}

fn normalize_source_text(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn normalize_source_amount(value: &str) -> String {
    let normalized = value.trim().replace(',', ".");
    let (integer, fraction) = normalized.split_once('.').unwrap_or((&normalized, ""));
    if integer.is_empty()
        || !integer.chars().all(|ch| ch.is_ascii_digit())
        || !fraction.chars().all(|ch| ch.is_ascii_digit())
        || fraction.len() > 2
        || normalized.matches('.').count() > 1
    {
        return format!("invalid:{}", normalized);
    }
    let integer = integer.trim_start_matches('0');
    let integer = if integer.is_empty() { "0" } else { integer };
    let fraction = match fraction.len() {
        0 => "00".to_string(),
        1 => format!("{}0", fraction),
        _ => fraction.to_string(),
    };
    format!("{}.{}", integer, fraction)
}

pub(crate) fn rhai_parse_csv_record(input: rhai::ImmutableString) -> String {
    let result = parse_csv_record(input.as_str());
    match result {
        Ok(fields) => serde_json::json!({"success": true, "fields": fields}).to_string(),
        Err(error) => serde_json::json!({"success": false, "error": error}).to_string(),
    }
}

fn parse_csv_record(input: &str) -> Result<Vec<String>> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut quoted = false;
    let mut quote_closed = false;

    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                    quote_closed = true;
                }
            } else {
                field.push(ch);
            }
            continue;
        }

        match ch {
            ',' => {
                fields.push(std::mem::take(&mut field));
                quote_closed = false;
            }
            '"' if field.trim().is_empty() && !quote_closed => {
                field.clear();
                quoted = true;
            }
            '\r' | '\n' if chars.peek().is_none() => {}
            _ if quote_closed && ch.is_whitespace() => {}
            _ if quote_closed => return Err("texto inesperado após campo entre aspas".to_string()),
            _ => field.push(ch),
        }
    }

    if quoted {
        return Err("campo entre aspas não foi fechado".to_string());
    }

    fields.push(field);
    Ok(fields)
}

// @story foundation:UserStory_1773785324249
// @ac foundation:AcceptanceCriterion_1780672185746
// @ac foundation:AcceptanceCriterion_1780672185784
// @ac foundation:AcceptanceCriterion_1780672185819
// @ac foundation:AcceptanceCriterion_1780672185852
// @ac foundation:AcceptanceCriterion_1780672185886
pub async fn execute_code_task(
    app: &AppHandle,
    node_iri: &str,
    ctx: &mut ExecutionContext,
) -> Result<String> {
    let executor = app.state::<DbExecutor>();

    let script = executor
        .read({
            let node_iri = node_iri.to_string();
            move |conn| {
                get_literal_property(conn, &node_iri, "foundation:script")
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("CodeTask {} has no script", node_iri))
            }
        })
        .await?;

    let output_property_iri = executor
        .read({
            let node_iri = node_iri.to_string();
            move |conn| {
                get_iri_property(conn, &node_iri, "foundation:outputProperty")
                    .map_err(|e| e.to_string())
            }
        })
        .await?;

    let script = interpolate(&script, ctx);
    let ctx_clone = ctx.clone();
    let app_clone = app.clone();
    let handle = Handle::current();

    let output =
        tokio::task::spawn_blocking(move || run_script(&script, &ctx_clone, &app_clone, &handle))
            .await
            .map_err(|e| e.to_string())??;

    if let (Some(prop), Some(control)) = (output_property_iri, ctx.get("self").cloned()) {
        let dry_run = ctx.get("dryRun").is_some_and(|value| value == "true");
        if dry_run {
            super::context::set_output_property_overlay(ctx, &control, &prop, &output);
        } else if !output.is_empty() {
            persist_output_property(&executor, &control, &prop, &output).await?;
        } else {
            log_backend("warn", &format!(
                "[code_task] outputProperty {} configured but script returned empty string — controlInstance {} was not written",
                prop, control
            ));
        }
    }

    Ok(output)
}

async fn persist_output_property(
    executor: &DbExecutor,
    control_iri: &str,
    property_iri: &str,
    output: &str,
) -> Result<()> {
    let control_iri = control_iri.to_string();
    let property_iri = property_iri.to_string();
    let output = output.to_string();
    let error_control = control_iri.clone();
    let error_property = property_iri.clone();

    executor
        .write(move |conn| {
            match split_iri_lines(&output) {
                Some(iris) => {
                    let refs: Vec<&str> = iris.iter().map(|iri| iri.as_str()).collect();
                    replace_all_property_iris(
                        conn,
                        &control_iri,
                        &property_iri,
                        &refs,
                        "process_automation",
                    )
                    .map_err(|error| error.to_string())?;
                }
                None => {
                    replace_all_property_literals(
                        conn,
                        &control_iri,
                        &property_iri,
                        &[output.as_str()],
                        "process_automation",
                    )
                    .map_err(|error| error.to_string())?;
                }
            }
            Ok(String::new())
        })
        .await
        .map(|_| ())
        .map_err(|error| {
            let message = format!(
                "[code_task] failed to write output to outputProperty {} on {}: {}",
                error_property, error_control, error
            );
            log_backend("error", &message);
            message
        })
}

pub(crate) fn dynamic_to_json_value(v: rhai::Dynamic) -> serde_json::Value {
    if v.is_unit() {
        return serde_json::Value::Null;
    }
    if let Some(b) = v.clone().try_cast::<bool>() {
        return serde_json::Value::Bool(b);
    }
    if let Some(i) = v.clone().try_cast::<i64>() {
        return serde_json::Value::Number(i.into());
    }
    if let Some(f) = v.clone().try_cast::<f64>() {
        return serde_json::json!(f);
    }
    if let Some(s) = v.clone().try_cast::<String>() {
        return serde_json::Value::String(s);
    }
    if let Some(arr) = v.clone().try_cast::<rhai::Array>() {
        let items: Vec<serde_json::Value> = arr.into_iter().map(dynamic_to_json_value).collect();
        return serde_json::Value::Array(items);
    }
    if let Some(map) = v.try_cast::<rhai::Map>() {
        let obj: serde_json::Map<String, serde_json::Value> = map
            .into_iter()
            .map(|(k, val)| (k.to_string(), dynamic_to_json_value(val)))
            .collect();
        return serde_json::Value::Object(obj);
    }
    serde_json::Value::Null
}

fn rhai_to_json(value: rhai::Dynamic) -> String {
    serde_json::to_string(&dynamic_to_json_value(value)).unwrap_or_else(|_| "null".to_string())
}

pub(crate) fn register_rhai_json_helpers(engine: &mut rhai::Engine) {
    // Rhai's standard map `to_json` formatter uses Debug escaping, which can
    // emit Rust-style `\\u{...}` sequences. Register concrete overloads so
    // map/array values use serde_json instead of that built-in formatter.
    engine.register_fn("to_json", rhai_to_json);
    engine.register_fn("to_json", |value: rhai::Map| {
        rhai_to_json(rhai::Dynamic::from_map(value))
    });
    engine.register_fn("to_json", |value: rhai::Array| {
        rhai_to_json(rhai::Dynamic::from_array(value))
    });
}

pub(crate) fn json_value_to_dynamic(v: serde_json::Value) -> rhai::Dynamic {
    match v {
        serde_json::Value::Null => rhai::Dynamic::UNIT,
        serde_json::Value::Bool(b) => rhai::Dynamic::from(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rhai::Dynamic::from(i)
            } else if let Some(f) = n.as_f64() {
                rhai::Dynamic::from(f)
            } else {
                rhai::Dynamic::UNIT
            }
        }
        serde_json::Value::String(s) => rhai::Dynamic::from(s),
        serde_json::Value::Array(arr) => {
            let a: rhai::Array = arr.into_iter().map(json_value_to_dynamic).collect();
            rhai::Dynamic::from_array(a)
        }
        serde_json::Value::Object(obj) => {
            let mut map = rhai::Map::new();
            for (k, val) in obj {
                map.insert(k.into(), json_value_to_dynamic(val));
            }
            rhai::Dynamic::from_map(map)
        }
    }
}

const DRY_RUN_WRITE_TOOLS: &[&str] = &[
    "assert_individual",
    "add_property_values",
    "replace_property_values",
    "remove_property_values",
    "clear_property",
    "retract_individual",
    "retract_individuals_bulk",
    "retract_class",
    "retract_property",
    "define_class",
    "define_property",
    "run_automation",
    "datasync_upsert_item",
    "datasync_materialize_attachment",
    "datasync_mark_raw_error",
    "datasync_requeue_deferred",
    "datasync_create_source",
    "datasync_run",
    "datasync_finalize_run",
    "datasync_retry_transform",
];

fn dry_run_allows_tool(tool_name: &str) -> bool {
    DRY_RUN_WRITE_TOOLS.contains(&tool_name) || is_read_only_tool(tool_name)
}

fn set_dry_run_deadline(engine: &mut rhai::Engine, deadline: std::time::Instant) {
    engine.on_progress(move |_| {
        (std::time::Instant::now() >= deadline)
            .then(|| rhai::Dynamic::from("Dry run deadline exceeded"))
    });
}

fn dry_run_mock(tool_name: &str) -> String {
    if tool_name == "assert_individual" {
        let mock_iri = format!(
            "dryrun:mock_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        serde_json::json!({
            "success": true,
            "result": {"operationsCompleted": 1, "results": [{"iri": mock_iri}]},
            "error": null
        })
        .to_string()
    } else if tool_name == "datasync_upsert_item" {
        let mock_iri = format!(
            "dryrun:mock_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        );
        serde_json::json!({
            "success": true,
            "result": {"entity_iri": mock_iri},
            "error": null
        })
        .to_string()
    } else if tool_name == "datasync_finalize_run" {
        serde_json::json!({"success": true, "result": {"status": "dry_run"}, "error": null}).to_string()
    } else if tool_name == "datasync_materialize_attachment" {
        serde_json::json!({
            "success": true,
            "result": {"file_iris": ["dryrun:mock_attachment"]},
            "error": null
        }).to_string()
    } else {
        r#"{"success":true,"result":null,"error":null}"#.to_string()
    }
}

thread_local! {
    /// Accumulates write-tool calls intercepted during a dry_run execution.
    /// Cleared by `run_script_dry_run_collect` before each invocation.
    static DRY_RUN_INTERCEPTED: std::cell::RefCell<Vec<serde_json::Value>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Run `script` with `dryRun=true` and return `(script_output, intercepted_write_calls)`.
///
/// The second element lists every write-tool call that was intercepted, each as
/// `{"tool": "<name>", "params": <json>}`.  This lets callers surface what *would*
/// have been persisted without actually persisting anything.
pub(crate) fn run_script_dry_run_collect(
    script: &str,
    ctx: &ExecutionContext,
    app: &AppHandle,
    handle: &Handle,
) -> Result<(String, Vec<serde_json::Value>)> {
    DRY_RUN_INTERCEPTED.with(|cell| cell.borrow_mut().clear());
    let output = run_script(script, ctx, app, handle)?;
    let intercepted = DRY_RUN_INTERCEPTED.with(|cell| cell.borrow().clone());
    Ok((output, intercepted))
}

/// Parse contact-card syntax without mutating the ontology or interpreting identity.
/// The RAW record remains the source for properties whose encodings are unsupported.
pub(crate) fn rhai_parse_vcard(input: rhai::ImmutableString) -> String {
    use vcard::tree::cst::VcardCst;

    let mut cards = Vec::new();
    for parsed in VcardCst::parse_many(input.as_str()) {
        let mut card = match parsed {
            Ok(card) => card,
            Err(_) => return serde_json::json!({"success": false, "error": "vcard_parse_failed"}).to_string(),
        };
        let mut properties = Vec::new();
        for line in &mut card.props {
            let name = line.name.get().to_string();
            let parameters = line.params.iter().map(ToString::to_string).collect::<Vec<_>>();
            let mut encoding = encoding_rs::UTF_8;
            let mut supported = true;
            let mut quoted_printable = false;
            let mut seen_encoding = false;
            let mut seen_charset = false;
            for parameter in &line.params {
                let param_name = parameter.name.get();
                if param_name.eq_ignore_ascii_case("ENCODING") {
                    if seen_encoding || parameter.values.len() != 1 { supported = false; continue; }
                    seen_encoding = true;
                    let value = parameter.values[0].get().trim_matches('"');
                    if value.eq_ignore_ascii_case("QUOTED-PRINTABLE") { quoted_printable = true; }
                    else if !value.eq_ignore_ascii_case("8BIT") && !value.eq_ignore_ascii_case("7BIT") { supported = false; }
                } else if param_name.eq_ignore_ascii_case("CHARSET") {
                    if seen_charset || parameter.values.len() != 1 { supported = false; continue; }
                    seen_charset = true;
                    let label = parameter.values[0].get().trim_matches('"');
                    if let Some(found) = encoding_rs::Encoding::for_label(label.as_bytes()) { encoding = found; }
                    else { supported = false; }
                }
            }
            if quoted_printable {
                let bytes = line.value.decode_bytes();
                let mut i = 0;
                while i < bytes.len() {
                    if bytes[i] == b'=' {
                        if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                            supported = false;
                            break;
                        }
                        i += 3;
                    } else { i += 1; }
                }
            }
            let cursor = vcard::tree::value::cursor::VcardValueCursor { line };
            let bytes = cursor.quoted_printable();
            let (decoded, had_errors) = encoding.decode_without_bom_handling(&bytes);
            supported &= !had_errors;
            let value = supported.then(|| decoded.into_owned());
            properties.push(serde_json::json!({
                "name": name,
                "parameters": parameters,
                "value": value,
                "supported": supported,
            }));
        }
        cards.push(serde_json::json!({"properties": properties}));
    }
    if cards.is_empty() {
        return serde_json::json!({"success": false, "error": "vcard_empty"}).to_string();
    }
    serde_json::json!({"success": true, "cards": cards}).to_string()
}

pub(crate) fn run_script(
    script: &str,
    ctx: &ExecutionContext,
    app: &AppHandle,
    handle: &Handle,
) -> Result<String> {
    let mut engine = rhai::Engine::new();
    engine.set_max_operations(1_000_000);
    engine.set_max_string_size(10 * 1024 * 1024);
    engine.register_fn("sha256_hex", rhai_sha256_hex);
    engine.register_fn("replace_text", rhai_replace_text);
    engine.register_fn("normalize_money", rhai_normalize_money);
    engine.register_fn("trim_text", rhai_trim_text);
    engine.register_fn("escape_json_content", rhai_escape_json_content);
    engine.register_fn("normalize_date", rhai_normalize_date);
    engine.register_fn("c6_source_key", rhai_c6_source_key);
    engine.register_fn("csv_parse_record", rhai_parse_csv_record);
    engine.register_fn("parse_vcard", rhai_parse_vcard);
    engine.register_fn(
        "datasync_entity_iri",
        |namespace: rhai::ImmutableString, class: rhai::ImmutableString, external_id: rhai::ImmutableString| {
            crate::core_ontology::data_sync::build_deterministic_iri(
                namespace.as_str(), class.as_str(), external_id.as_str(),
            )
        },
    );
    let dry_run = ctx.get("dryRun").map(|v| v == "true").unwrap_or(false);
    if dry_run {
        // A timed-out caller can leave a blocking script running. Stop it at
        // the next Rhai operation once its own deadline has elapsed.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        set_dry_run_deadline(&mut engine, deadline);
    }
    engine.register_fn("datasync_acknowledge_item", {
        let app = app.clone();
        let handle = handle.clone();
        move |raw_record_iri: rhai::ImmutableString| -> bool {
            if dry_run {
                return false;
            }
            let executor = app.state::<DbExecutor>();
            match handle.block_on(crate::data_sync::integrated_library::acknowledge_item(
                executor.inner(),
                raw_record_iri.as_str(),
            )) {
                Ok(()) => true,
                Err(error) => {
                    log_backend("warn", &format!("[code_task] Data Sync source acknowledgement failed: {error}"));
                    false
                }
            }
        }
    });

    engine.register_fn("mcp", {
        let app = app.clone();
        let handle = handle.clone();
        move |tool_name: rhai::ImmutableString, params_json: rhai::ImmutableString| -> String {
            let tool_name = tool_name.to_string();
            let args = match parse_mcp_params(&tool_name, params_json.as_str()) {
                Ok(args) => args,
                Err(error) => return mcp_error_result(error),
            };
            if dry_run && DRY_RUN_WRITE_TOOLS.contains(&tool_name.as_str()) {
                if tool_name == "datasync_upsert_item" {
                    if let Err(error) = crate::ai::functions::data_sync::validate_datasync_upsert_shape(&args) {
                        return mcp_error_result(format!(
                            "MCP tool '{}' parameters are invalid: {}",
                            tool_name, error
                        ));
                    }
                }
                log_backend(
                    "info",
                    &format!(
                        "[code_task] dry_run: intercepted write tool '{}'",
                        tool_name
                    ),
                );
                DRY_RUN_INTERCEPTED.with(|cell| {
                    cell.borrow_mut().push(serde_json::json!({
                        "tool": tool_name,
                        "params": args,
                    }));
                });
                return dry_run_mock(&tool_name);
            }
            if dry_run && !dry_run_allows_tool(&tool_name) {
                return mcp_error_result(format!(
                    "MCP tool '{tool_name}' is unavailable during a dry run"
                ));
            }
            let call = ToolCall {
                name: tool_name,
                arguments: args,
            };
            let executor = app.state::<DbExecutor>();
            let app_inner = app.clone();
            match mcp_tool_route(&call.name) {
                McpToolRoute::Async => {
                    let r = handle.block_on(execute_async_tool(&call, Some(&app_inner)));
                    serde_json::to_string(&serde_json::json!({
                        "success": r.success,
                        "result": r.result,
                        "error": r.error,
                    }))
                    .unwrap_or_else(|e| {
                        serde_json::json!({"success": false, "result": null, "error": e.to_string()})
                            .to_string()
                    })
                }
                McpToolRoute::Read => handle
                    .block_on(executor.read(move |conn| {
                        let r = execute_read_only_tool(conn, &call);
                        serde_json::to_string(&serde_json::json!({
                            "success": r.success,
                            "result": r.result,
                            "error": r.error,
                        }))
                        .map_err(|e| e.to_string())
                    }))
                    .unwrap_or_else(|e| {
                        serde_json::json!({"success": false, "result": null, "error": e})
                            .to_string()
                    }),
                McpToolRoute::Write => handle
                    .block_on(executor.write(move |conn| {
                        let r = execute_tool(conn, &call, Some(&app_inner), None);
                        serde_json::to_string(&serde_json::json!({
                            "success": r.success,
                            "result": r.result,
                            "error": r.error,
                        }))
                        .map_err(|e| e.to_string())
                    }))
                    .unwrap_or_else(|e| {
                        serde_json::json!({"success": false, "result": null, "error": e})
                            .to_string()
                    }),
            }
        }
    });

    engine.register_fn("ctx_get", {
        let ctx = ctx.clone();
        move |key: rhai::ImmutableString| -> String {
            ctx.get(key.as_str()).cloned().unwrap_or_default()
        }
    });

    engine.register_fn(
        "parse_json",
        |json_str: rhai::ImmutableString| -> rhai::Dynamic {
            let v: serde_json::Value =
                serde_json::from_str(&json_str).unwrap_or(serde_json::Value::Null);
            json_value_to_dynamic(v)
        },
    );

    engine.register_fn(
        "join",
        |arr: rhai::Array, sep: rhai::ImmutableString| -> String {
            arr.iter()
                .map(|d| d.clone().try_cast::<String>().unwrap_or_default())
                .collect::<Vec<_>>()
                .join(sep.as_str())
        },
    );

    engine.register_fn("owl_get_property", {
        let app = app.clone();
        let handle = handle.clone();
        let context = ctx.clone();
        move |iri: rhai::ImmutableString, prop_iri: rhai::ImmutableString| -> String {
            let iri_s = iri.to_string();
            let prop_iri_s = prop_iri.to_string();
            if let Some(values) = super::context::output_property_overlay_values(
                &context,
                &iri_s,
                &prop_iri_s,
            ) {
                return serde_json::to_string(&values).unwrap_or_else(|_| "[]".to_string());
            }
            let executor = app.state::<DbExecutor>();
            let values = handle
                .block_on(executor.read(move |conn| {
                    get_all_property_values(conn, &iri_s, &prop_iri_s).map_err(|e| e.to_string())
                }))
                .unwrap_or_default();
            serde_json::to_string(&values).unwrap_or_else(|_| "[]".to_string())
        }
    });

    engine.register_fn("owl_get_one", {
        let app = app.clone();
        let handle = handle.clone();
        let context = ctx.clone();
        move |iri: rhai::ImmutableString, prop_iri: rhai::ImmutableString| -> String {
            let iri_s = iri.to_string();
            let prop_iri_s = prop_iri.to_string();
            if let Some(values) = super::context::output_property_overlay_values(
                &context,
                &iri_s,
                &prop_iri_s,
            ) {
                return values.into_iter().next().unwrap_or_default();
            }
            let executor = app.state::<DbExecutor>();
            let values = handle
                .block_on(executor.read(move |conn| {
                    get_all_property_values(conn, &iri_s, &prop_iri_s).map_err(|e| e.to_string())
                }))
                .unwrap_or_default();
            values.into_iter().next().unwrap_or_default()
        }
    });

    engine.register_fn("owl_set_property", {
        let app = app.clone();
        let handle = handle.clone();
        move |iri: rhai::ImmutableString, prop_iri: rhai::ImmutableString, value: rhai::ImmutableString| -> String {
            let tool_name = "replace_property_values".to_string();
            if dry_run && DRY_RUN_WRITE_TOOLS.contains(&tool_name.as_str()) {
                log_backend("info", &format!("[code_task] dry_run: intercepted owl_set_property on {} {}", iri, prop_iri));
                DRY_RUN_INTERCEPTED.with(|cell| {
                    cell.borrow_mut().push(serde_json::json!({
                        "tool": "owl_set_property",
                        "params": {"iri": iri.as_str(), "property_iri": prop_iri.as_str(), "value": value.as_str()},
                    }));
                });
                return dry_run_mock(&tool_name);
            }
            let args = serde_json::json!({
                "operations": [{"iri": iri.as_str(), "property_iri": prop_iri.as_str(), "values": [value.as_str()]}]
            });
            let call = ToolCall { name: tool_name, arguments: args };
            let executor = app.state::<DbExecutor>();
            let app_inner = app.clone();
            handle
                .block_on(executor.write(move |conn| {
                    let r = execute_tool(conn, &call, Some(&app_inner), None);
                    serde_json::to_string(&serde_json::json!({
                        "success": r.success,
                        "result": r.result,
                        "error": r.error,
                    }))
                    .map_err(|e| e.to_string())
                }))
                .unwrap_or_else(|e| {
                    serde_json::json!({"success": false, "result": null, "error": e}).to_string()
                })
        }
    });

    engine.register_fn("owl_assert", {
        let app = app.clone();
        let handle = handle.clone();
        move |class_iri: rhai::ImmutableString, label: rhai::ImmutableString| -> String {
            let tool_name = "assert_individual".to_string();
            if dry_run && DRY_RUN_WRITE_TOOLS.contains(&tool_name.as_str()) {
                log_backend(
                    "info",
                    &format!(
                        "[code_task] dry_run: intercepted owl_assert for class {}",
                        class_iri
                    ),
                );
                DRY_RUN_INTERCEPTED.with(|cell| {
                    cell.borrow_mut().push(serde_json::json!({
                        "tool": "owl_assert",
                        "params": {"class_iri": class_iri.as_str(), "label": label.as_str()},
                    }));
                });
                return dry_run_mock(&tool_name);
            }
            let args = serde_json::json!({
                "operations": [{"class_iri": class_iri.as_str(), "label": label.as_str()}]
            });
            let call = ToolCall {
                name: tool_name,
                arguments: args,
            };
            let executor = app.state::<DbExecutor>();
            let app_inner = app.clone();
            let result_json = handle
                .block_on(executor.write(move |conn| {
                    let r = execute_tool(conn, &call, Some(&app_inner), None);
                    serde_json::to_string(&serde_json::json!({
                        "success": r.success,
                        "result": r.result,
                        "error": r.error,
                    }))
                    .map_err(|e| e.to_string())
                }))
                .unwrap_or_else(|e| {
                    serde_json::json!({"success": false, "result": null, "error": e}).to_string()
                });
            let v: serde_json::Value =
                serde_json::from_str(&result_json).unwrap_or(serde_json::Value::Null);
            v["result"]["results"][0]["iri"]
                .as_str()
                .unwrap_or("")
                .to_string()
        }
    });

    engine.register_fn("owl_read_file", |path: rhai::ImmutableString| -> String {
        std::fs::read_to_string(path.as_str()).unwrap_or_default()
    });

    register_rhai_json_helpers(&mut engine);

    engine.register_fn("log", {
        move |msg: rhai::ImmutableString| {
            log_backend("info", &format!("[rhai] {}", msg.as_str()));
        }
    });

    engine.register_fn("today", || -> String {
        Utc::now().format("%Y-%m-%d").to_string()
    });

    engine.register_fn("today_plus", |days: i64| -> String {
        (Utc::now() + chrono::Duration::days(days))
            .format("%Y-%m-%d")
            .to_string()
    });

    log_backend("info", "[code_task] Evaluating Rhai script");

    let dynamic: rhai::Dynamic = engine.eval(script).map_err(|e| extract_rhai_message(*e))?;
    Ok(dynamic.try_cast::<String>().unwrap_or_default())
}

/// Extracts a human-readable message from a Rhai evaluation error.
///
/// For `throw "msg"` the inner Dynamic is a string; for other runtime errors
/// the message is taken from the inner Dynamic's string representation when
/// available, and falls back to the full error display otherwise.
fn extract_rhai_message(err: rhai::EvalAltResult) -> String {
    match err {
        rhai::EvalAltResult::ErrorRuntime(val, _) => {
            let s = val
                .clone()
                .try_cast::<String>()
                .unwrap_or_else(|| val.to_string());
            if s.is_empty() {
                "Script runtime error".to_string()
            } else {
                s
            }
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_rejects_unregistered_tools_and_stops_at_deadline() {
        assert!(dry_run_allows_tool("describe_individual"));
        assert!(dry_run_allows_tool("datasync_upsert_item"));
        assert!(!dry_run_allows_tool("datasync_set_transform"));
        assert!(!dry_run_allows_tool("unknown_write_tool"));
        let mut engine = rhai::Engine::new();
        set_dry_run_deadline(&mut engine, std::time::Instant::now());
        assert!(engine.eval::<rhai::Dynamic>("loop {}").is_err());
    }

    #[test]
    fn parse_vcard_helper_retains_multiple_identifiers_parameters_and_folding() {
        let mut engine = rhai::Engine::new();
        engine.register_fn("parse_vcard", rhai_parse_vcard);
        super::super::script_validator::compile_script("parse_vcard(\"BEGIN:VCARD\")")
            .expect("CodeTask validator must accept the parser helper");
        for version in ["2.1", "3.0", "4.0"] {
            let card = format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Example\\, Person\r\nNOTE:Line\\;x\\\\y\\nnext\r\nEMAIL;TYPE=work:first@example.invalid\r\nEMAIL;TYPE=home:second@example.invalid\r\nTEL;TYPE=cell:+12345\r\n 67890\r\nEND:VCARD\r\n");
            let mut scope = rhai::Scope::new();
            scope.push("card", card);
            let output: String = engine.eval_with_scope(&mut scope, "parse_vcard(card)").unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
            assert_eq!(parsed["success"], true);
            let properties = parsed["cards"][0]["properties"].as_array().unwrap();
            let emails = properties.iter().filter(|p| p["name"] == "EMAIL").collect::<Vec<_>>();
            assert_eq!(emails.len(), 2);
            assert_eq!(emails[0]["value"], "first@example.invalid");
            assert_eq!(emails[0]["parameters"][0], "TYPE=work");
            let phone = properties.iter().find(|p| p["name"] == "TEL").unwrap();
            assert_eq!(phone["value"], "+1234567890");
            assert_eq!(phone["parameters"][0], "TYPE=cell");
            let expected_name = if version == "2.1" { "Example\\, Person" } else { "Example, Person" };
            let expected_note = if version == "2.1" { "Line;x\\\\y\\nnext" } else { "Line;x\\y\nnext" };
            assert_eq!(properties.iter().find(|p| p["name"] == "FN").unwrap()["value"], expected_name);
            assert_eq!(properties.iter().find(|p| p["name"] == "NOTE").unwrap()["value"], expected_note);
        }
    }

    #[test]
    fn parse_vcard_helper_decodes_supported_encodings_and_marks_invalid_values() {
        let encoded = rhai_parse_vcard("BEGIN:VCARD\r\nVERSION:2.1\r\nEMAIL;ENCODING=QUOTED-PRINTABLE:user=40example.invalid\r\nEND:VCARD\r\n".into());
        let parsed: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        let property = parsed["cards"][0]["properties"].as_array().unwrap().iter().find(|p| p["name"] == "EMAIL").unwrap();
        assert_eq!(property["supported"], true);
        assert_eq!(property["value"], "user@example.invalid");
        assert_eq!(property["parameters"][0], "ENCODING=QUOTED-PRINTABLE");
        let charset = rhai_parse_vcard("BEGIN:VCARD\r\nVERSION:2.1\r\nFN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:Caf=E9\r\nEND:VCARD\r\n".into());
        let parsed: serde_json::Value = serde_json::from_str(&charset).unwrap();
        let property = parsed["cards"][0]["properties"].as_array().unwrap().iter().find(|p| p["name"] == "FN").unwrap();
        assert_eq!(property["value"], "Café");
        assert_eq!(property["supported"], true);
        let bad = rhai_parse_vcard("BEGIN:VCARD\r\nVERSION:2.1\r\nTEL:+1234567890\r\nEMAIL;ENCODING=QUOTED-PRINTABLE:user=ZZ\r\nEMAIL;CHARSET=unknown-charset:a@example.invalid\r\nEND:VCARD\r\n".into());
        let parsed: serde_json::Value = serde_json::from_str(&bad).unwrap();
        for property in parsed["cards"][0]["properties"].as_array().unwrap().iter().filter(|p| p["name"] == "EMAIL") {
            assert_eq!(property["supported"], false);
            assert!(property["value"].is_null());
        }
        assert!(parsed["cards"][0]["properties"].as_array().unwrap().iter().any(|p| p["name"] == "TEL" && p["supported"] == true));
        let empty = rhai_parse_vcard("".into());
        assert_eq!(serde_json::from_str::<serde_json::Value>(&empty).unwrap()["error"], "vcard_empty");
    }

    #[test]
    fn parse_vcard_helper_handles_multiple_cards_and_rejects_partial_parse() {
        let first = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:First\r\nEMAIL:first@example.invalid\r\nEND:VCARD\r\n";
        let second = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Second\r\nTEL:+1234567890\r\nEND:VCARD\r\n";
        let parsed: serde_json::Value = serde_json::from_str(&rhai_parse_vcard(format!("{first}{second}").into())).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["cards"].as_array().unwrap().len(), 2);
        let second_properties = parsed["cards"][1]["properties"].as_array().unwrap();
        assert!(second_properties.iter().any(|p| p["name"] == "TEL" && p["value"] == "+1234567890"));

        let invalid = "BEGIN:VCARD\r\nVERSION:4.0\r\nINVALID_NO_COLON\r\nEND:VCARD\r\n";
        let result = rhai_parse_vcard(format!("{first}{invalid}").into());
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["success"], false);
        assert_eq!(parsed["error"], "vcard_parse_failed");
        assert!(parsed.get("cards").is_none());
        assert!(!result.contains("first@example.invalid"));
    }

    #[tokio::test]
    async fn output_property_write_persists_successful_result() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("code-task-output-success.db");
        let conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let executor = DbExecutor::new(conn, db_path);

        persist_output_property(&executor, "test:control", "test:output", "result").await.unwrap();

        assert_eq!(
            executor
                .read(|conn| get_literal_property(conn, "test:control", "test:output")
                    .map_err(|error| error.to_string()))
                .await
                .unwrap()
                .as_deref(),
            Some("result"),
        );
    }

    #[tokio::test]
    async fn output_property_write_failure_is_propagated_and_keeps_previous_value() {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("code-task-output-failure.db");
        let conn = crate::eavto::connection::initialize_db(&db_path).unwrap();
        let executor = DbExecutor::new(conn, db_path);
        persist_output_property(&executor, "test:control", "test:output", "previous")
            .await
            .unwrap();
        executor
            .write(|conn| {
                conn.execute_batch("PRAGMA query_only = ON")
                    .map_err(|error| error.to_string())?;
                Ok(String::new())
            })
            .await
            .unwrap();

        let error = persist_output_property(&executor, "test:control", "test:output", "next")
            .await
            .expect_err("a read-only SQLite connection must reject output persistence");
        assert!(error.contains("outputProperty test:output on test:control"));
        assert!(error.contains("readonly"), "unexpected error: {error}");
        assert_eq!(
            executor
                .read(|conn| get_literal_property(conn, "test:control", "test:output")
                    .map_err(|error| error.to_string()))
                .await
                .unwrap()
                .as_deref(),
            Some("previous"),
        );
    }

    #[test]
    fn routes_read_only_sync_tools_away_from_serial_write_pool() {
        assert_eq!(
            mcp_tool_route("datasync_inspect_raw"),
            McpToolRoute::Read
        );
        assert_eq!(
            mcp_tool_route("datasync_lookup_sync_target"),
            McpToolRoute::Read
        );
        assert_eq!(
            mcp_tool_route("datasync_upsert_item"),
            McpToolRoute::Async
        );
        assert_eq!(
            mcp_tool_route("datasync_mark_raw_error"),
            McpToolRoute::Write
        );
        assert_eq!(mcp_tool_route("datasync_materialize_attachment"), McpToolRoute::Async);
    }

    #[test]
    fn catalog_finalization_is_async_and_intercepted_for_dry_run() {
        assert_eq!(mcp_tool_route("datasync_finalize_run"), McpToolRoute::Async);
        assert!(DRY_RUN_WRITE_TOOLS.contains(&"datasync_finalize_run"));
        let response: serde_json::Value = serde_json::from_str(&dry_run_mock("datasync_finalize_run")).unwrap();
        assert_eq!(response["result"]["status"], "dry_run");
    }

    #[test]
    fn mcp_params_reject_invalid_json_and_non_objects_without_echoing_input() {
        let invalid_payload = r#"{"data_source_iri": "personal-source", "broken"}"#;
        let error = parse_mcp_params("datasync_upsert_item", invalid_payload).unwrap_err();
        assert!(error.starts_with("MCP tool 'datasync_upsert_item' parameters are not valid JSON (syntax error: "));
        assert!(error.contains("error: "));
        assert!(error.contains("line 1, column "));
        assert!(error.contains(format!("{} bytes", invalid_payload.len()).as_str()));
        assert!(!error.contains("personal-source"));

        for params in ["null", "[]", "\"text\""] {
            assert_eq!(
                parse_mcp_params("datasync_upsert_item", params).unwrap_err(),
                "MCP tool 'datasync_upsert_item' parameters must be a JSON object"
            );
        }
        assert_eq!(
            parse_mcp_params("datasync_upsert_item", r#"{"data_source_iri":"source"}"#)
                .unwrap()["data_source_iri"],
            "source"
        );
    }

    fn test_engine(ctx: ExecutionContext) -> rhai::Engine {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(1_000_000);
        engine.register_fn("sha256_hex", rhai_sha256_hex);
        engine.register_fn("replace_text", rhai_replace_text);
        engine.register_fn("normalize_money", rhai_normalize_money);
        engine.register_fn("trim_text", rhai_trim_text);
        engine.register_fn("escape_json_content", rhai_escape_json_content);
        engine.register_fn("normalize_date", rhai_normalize_date);
        engine.register_fn("c6_source_key", rhai_c6_source_key);
        engine.register_fn("csv_parse_record", rhai_parse_csv_record);
        engine.register_fn(
            "mcp",
            |_: rhai::ImmutableString, _: rhai::ImmutableString| -> String {
                r#"{"success":true,"result":null,"error":null}"#.to_string()
            },
        );
        engine.register_fn("ctx_get", move |key: rhai::ImmutableString| -> String {
            ctx.get(key.as_str()).cloned().unwrap_or_default()
        });
        register_rhai_json_helpers(&mut engine);
        engine.register_fn("log", |_msg: rhai::ImmutableString| {});
        engine
    }

    #[test]
    fn csv_record_parser_supports_quoted_commas_and_escaped_quotes() {
        assert_eq!(
            parse_csv_record(r#"2026-01-02,"Compra, mercado","Ele disse ""oi""""#).unwrap(),
            vec![
                "2026-01-02".to_string(),
                "Compra, mercado".to_string(),
                "Ele disse \"oi\"".to_string()
            ]
        );
    }

    #[test]
    fn csv_record_parser_rejects_unclosed_quotes() {
        assert!(parse_csv_record("2026-01-02,\"incompleto").is_err());
    }

    #[test]
    fn c6_source_key_is_stable_after_normalization_and_sensitive_to_occurrence() {
        let first = rhai_c6_source_key(
            " account  123 ".into(),
            "2026-01-02".into(),
            "debit".into(),
            "0005,0".into(),
            " MERCADO   CENTRAL ".into(),
            " COMPRA,   CARTAO ".into(),
            1,
        );
        let normalized = rhai_c6_source_key(
            "account 123".into(),
            "2026-01-02".into(),
            "DEBIT".into(),
            "5.00".into(),
            "mercado central".into(),
            "compra, cartao".into(),
            1,
        );
        let duplicate = rhai_c6_source_key(
            "account 123".into(),
            "2026-01-02".into(),
            "debit".into(),
            "5.00".into(),
            "mercado central".into(),
            "compra, cartao".into(),
            2,
        );
        assert_eq!(first, normalized);
        assert_ne!(first, duplicate);
        assert!(first.starts_with("c6:sha256:"));
        assert_eq!(
            rhai_c6_source_key(
                "account".into(),
                "2026-01-02".into(),
                "debit".into(),
                "5.123".into(),
                "title".into(),
                "description".into(),
                1,
            ),
            ""
        );
    }

    #[test]
    fn sha256_helper_returns_prefixed_digest() {
        assert_eq!(
            rhai_sha256_hex("abc".into()),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn c6_money_normalizer_handles_decimal_and_grouping_separators() {
        assert_eq!(rhai_normalize_money("12,50".into()), "12.50");
        assert_eq!(rhai_normalize_money("1.234,5".into()), "1234.50");
        assert_eq!(rhai_normalize_money("1234.50".into()), "1234.50");
        assert_eq!(rhai_normalize_money("12,345".into()), "");
    }

    #[test]
    fn json_content_escaper_omits_surrounding_quotes_and_escapes_content() {
        assert_eq!(rhai_escape_json_content("a\"b".into()), "a\\\"b");
    }

    #[test]
    fn bank_date_normalizer_rejects_invalid_dates() {
        assert_eq!(rhai_normalize_date("02/11/2026".into()), "2026-11-02");
        assert_eq!(rhai_normalize_date("2026-11-02".into()), "2026-11-02");
        assert_eq!(rhai_normalize_date("31/02/2026".into()), "");
    }

    #[test]
    fn ctx_get_returns_input_iris_injected_by_executor() {
        let mut ctx = ExecutionContext::new();
        ctx.insert("inputIRIs".to_string(), "foundation:File_123".to_string());
        let engine = test_engine(ctx);
        let result: rhai::Dynamic = engine.eval(r#"ctx_get("inputIRIs")"#).unwrap();
        assert_eq!(result.try_cast::<String>().unwrap(), "foundation:File_123");
    }

    #[test]
    fn ctx_get_missing_key_returns_empty_string() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result: rhai::Dynamic = engine.eval(r#"ctx_get("missing")"#).unwrap();
        assert_eq!(result.try_cast::<String>().unwrap(), "");
    }

    #[test]
    fn script_error_propagated_as_err() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result = engine.eval::<rhai::Dynamic>(r#"throw "custom error""#);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("custom error"));
    }

    #[test]
    fn script_returning_non_string_gives_empty_output() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result: rhai::Dynamic = engine.eval("42").unwrap();
        let output = result.try_cast::<String>().unwrap_or_default();
        assert_eq!(output, "");
    }

    #[test]
    fn script_sandbox_enforces_operation_limit() {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(100);
        engine.register_fn("ctx_get", |_: rhai::ImmutableString| -> String {
            String::new()
        });
        engine.register_fn(
            "mcp",
            |_: rhai::ImmutableString, _: rhai::ImmutableString| -> String { String::new() },
        );
        let result = engine.eval::<rhai::Dynamic>("loop {}");
        assert!(result.is_err());
    }

    fn test_engine_dry_run(ctx: ExecutionContext) -> rhai::Engine {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(1_000_000);
        let dry_run = ctx.get("dryRun").map(|v| v == "true").unwrap_or(false);
        engine.register_fn(
            "mcp",
            move |tool_name: rhai::ImmutableString, params: rhai::ImmutableString| -> String {
                if dry_run && DRY_RUN_WRITE_TOOLS.contains(&tool_name.as_str()) {
                    let params_val: serde_json::Value =
                        serde_json::from_str(params.as_str()).unwrap_or(serde_json::Value::Null);
                    DRY_RUN_INTERCEPTED.with(|cell| {
                        cell.borrow_mut().push(serde_json::json!({
                            "tool": tool_name.as_str(),
                            "params": params_val,
                        }));
                    });
                    dry_run_mock(tool_name.as_str())
                } else {
                    r#"{"success":true,"result":{"live":true},"error":null}"#.to_string()
                }
            },
        );
        engine.register_fn("ctx_get", move |key: rhai::ImmutableString| -> String {
            ctx.get(key.as_str()).cloned().unwrap_or_default()
        });
        register_rhai_json_helpers(&mut engine);
        engine.register_fn("log", |_msg: rhai::ImmutableString| {});
        engine
    }

    #[test]
    fn dry_run_intercepts_assert_individual_with_mock_iri() {
        let mut ctx = ExecutionContext::new();
        ctx.insert("dryRun".to_string(), "true".to_string());
        let engine = test_engine_dry_run(ctx);
        let result: String = engine
            .eval(r#"let r = mcp("assert_individual", "{}"); r"#)
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(v["success"].as_bool().unwrap());
        let iri = v["result"]["results"][0]["iri"].as_str().unwrap();
        assert!(
            iri.starts_with("dryrun:mock_"),
            "expected dryrun IRI, got: {}",
            iri
        );
    }

    #[test]
    fn dry_run_intercepts_replace_property_values() {
        let mut ctx = ExecutionContext::new();
        ctx.insert("dryRun".to_string(), "true".to_string());
        let engine = test_engine_dry_run(ctx);
        let result: String = engine
            .eval(r#"mcp("replace_property_values", "{}")"#)
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(v["success"].as_bool().unwrap());
        assert!(v["result"].is_null());
    }

    #[test]
    fn dry_run_intercepts_bulk_retract() {
        DRY_RUN_INTERCEPTED.with(|cell| cell.borrow_mut().clear());
        let mut ctx = ExecutionContext::new();
        ctx.insert("dryRun".to_string(), "true".to_string());
        let engine = test_engine_dry_run(ctx);
        let result: String = engine.eval(r#"mcp("retract_individuals_bulk", "{}")"#).unwrap();
        let value: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(value["success"], true);
        let calls = DRY_RUN_INTERCEPTED.with(|cell| cell.borrow().clone());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["tool"], "retract_individuals_bulk");
    }

    #[test]
    fn dry_run_allows_read_tools_through() {
        let mut ctx = ExecutionContext::new();
        ctx.insert("dryRun".to_string(), "true".to_string());
        let engine = test_engine_dry_run(ctx);
        let result: String = engine.eval(r#"mcp("search", "{}")"#).unwrap();
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(v["result"]["live"].as_bool().unwrap());
    }

    #[test]
    fn dry_run_intercepts_datasync_raw_state_mutators() {
        DRY_RUN_INTERCEPTED.with(|cell| cell.borrow_mut().clear());
        let mut ctx = ExecutionContext::new();
        ctx.insert("dryRun".to_string(), "true".to_string());
        let engine = test_engine_dry_run(ctx);
        engine
            .eval::<String>(r#"
                mcp("datasync_mark_raw_error", "{}");
                mcp("datasync_requeue_deferred", "{}");
                "ok"
            "#)
            .expect("RAW state mutations are intercepted in dry_run");
        let intercepted = DRY_RUN_INTERCEPTED.with(|cell| cell.borrow().clone());
        assert_eq!(intercepted.len(), 2);
        assert!(intercepted.iter().any(|call| call["tool"] == "datasync_mark_raw_error"));
        assert!(intercepted.iter().any(|call| call["tool"] == "datasync_requeue_deferred"));
    }

    #[test]
    fn without_dry_run_write_tools_pass_through() {
        let ctx = ExecutionContext::new();
        let engine = test_engine_dry_run(ctx);
        let result: String = engine.eval(r#"mcp("assert_individual", "{}")"#).unwrap();
        let v: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert!(v["result"]["live"].as_bool().unwrap());
    }

    #[test]
    fn extract_rhai_message_returns_thrown_string_without_position_noise() {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(1_000_000);
        let err = engine
            .eval::<rhai::Dynamic>(r#"throw "validation failed""#)
            .unwrap_err();
        let msg = extract_rhai_message(*err);
        assert_eq!(
            msg, "validation failed",
            "expected clean message, got: {}",
            msg
        );
    }

    #[test]
    fn extract_rhai_message_non_runtime_falls_back_to_display() {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(1_000_000);
        let err = engine.eval::<rhai::Dynamic>("let x = ;").unwrap_err();
        let msg = extract_rhai_message(*err);
        assert!(!msg.is_empty(), "expected non-empty fallback message");
    }

    #[test]
    fn to_json_serializes_map_to_json_string() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result: String = engine
            .eval(r#"let m = #{"key": "value", "num": 42}; to_json(m)"#)
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["key"].as_str().unwrap(), "value");
        assert_eq!(parsed["num"].as_i64().unwrap(), 42);
    }

    #[test]
    fn to_json_serializes_array() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result: String = engine.eval(r#"to_json([1, "two", true])"#).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed[0].as_i64().unwrap(), 1);
        assert_eq!(parsed[1].as_str().unwrap(), "two");
        assert!(parsed[2].as_bool().unwrap());
    }

    #[test]
    fn to_json_map_and_array_overloads_escape_unicode_and_json_controls() {
        let default_engine = rhai::Engine::new();
        let default_result: String = default_engine
            .eval(r#"let m = #{"text": "❤️"}; to_json(m)"#)
            .expect("Rhai's standard Map serializer should execute");
        assert!(
            serde_json::from_str::<serde_json::Value>(&default_result).is_err(),
            "the standard Map overload should demonstrate the invalid escape"
        );

        let engine = test_engine(ExecutionContext::new());
        let result: String = engine
            .eval(r#"let m = #{"text": "❤️", "escaped": "quote: \" and line\nnext"}; to_json(m)"#)
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed["text"], "❤️");
        assert_eq!(parsed["escaped"], "quote: \" and line\nnext");

        let result: String = engine
            .eval(r#"to_json([#{"text": "❤️"}])"#)
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap();
        assert_eq!(parsed[0]["text"], "❤️");
    }

    #[test]
    fn log_fn_does_not_panic() {
        let ctx = ExecutionContext::new();
        let engine = test_engine(ctx);
        let result: rhai::Dynamic = engine.eval(r#"log("hello from test"); 42"#).unwrap();
        assert_eq!(result.try_cast::<i64>().unwrap(), 42);
    }
}
