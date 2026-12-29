//! Optional, packaged macOS backend. Match exact artifacts, never a display label.
// @story foundation:UserStory_1776021428165
// @ac foundation:AcceptanceCriterion_1798500192048

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod service;
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
mod stream;
#[cfg(test)]
mod tests;

#[cfg(test)]
use super::native_chat::Tool;
use super::resolve_local_model;
#[cfg(test)]
use serde_json::json;
use std::path::Path;
#[cfg(test)]
use stream::Stream;

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn wire_tools(tools: &[super::native_chat::Tool]) -> serde_json::Value {
    // A CURIE is not a bare local name. Leave optional fields, nested payloads
    // and identifiers intact, and constrain only schemas that are already closed.
    let mut wire = serde_json::json!(tools);
    for item in wire.as_array_mut().expect("serialized tool list") {
        let fun = &mut item["function"];
        if fun["parameters"]["type"] == "object"
            && fun["parameters"]["additionalProperties"] == false
        {
            fun["strict"] = serde_json::json!(true);
        }
        if let Some(properties) = fun
            .get_mut("parameters")
            .and_then(|schema| schema.get_mut("properties"))
            .and_then(serde_json::Value::as_object_mut)
        {
            for (key, field) in properties {
                if (key == "iri" || key.ends_with("_iri")) && field["type"] == "string" {
                    let description = field["description"].as_str().unwrap_or_default();
                    field["description"] = serde_json::Value::String(
                        format!("{description} Copy the full IRI including the prefix and colon (e.g. foundation:Example_1).").trim().to_owned());
                }
            }
        }
    }
    wire
}

pub(crate) const MAX_CONTEXT: u32 = 32768;
pub(crate) const QWEN: &str = "Qwen4-35B-A3B-UD-IQ3_XXS-00001-of-00002.gguf";
const TABLE: &str = "Qwen4-35B-A3B-UD-IQ3_XXS-00002-of-00002.gguf";
const DRAFT: &str = "Qwen4-35B-A3B-DFlash2";
pub(crate) const TOTAL_BYTES: u64 = 17_301_864_544 + 11_520_258_240 + 790_326_328;
const NEEDS_SPLASH:&str="This Qwen4 artifact requires the packaged Splash 1.9.3 runtime on Apple Silicon M3 or later with macOS 26.4 or later. Select an installed llama.cpp model on other systems.";
#[derive(PartialEq, Eq, Debug)]
pub(crate) enum Backend {
    Llama,
    Splash,
}

fn choose(id: &str, mac: bool, installed: bool) -> Result<Backend, String> {
    if id == QWEN {
        if mac && installed {
            return Ok(Backend::Splash);
        }
        return Err(NEEDS_SPLASH.into());
    }
    resolve_local_model(id).map(|_| Backend::Llama)
}

#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
fn supported_mac(brand: &str, version: &str) -> bool {
    let Some(chip) = brand
        .trim()
        .strip_prefix("Apple M")
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return false;
    };
    let mut parts = version.trim().split('.').map(|s| s.parse::<u32>());
    matches!((parts.next(),parts.next()),(Some(Ok(major)),Some(Ok(minor))) if chip>=3 && (major,minor)>=(26,4))
}

pub(crate) fn backend(id: &str) -> Result<Backend, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if id == QWEN {
        return choose(id, service::hardware(), service::bundle().is_ok());
    }
    choose(id, false, false)
}

pub(crate) fn available(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    path.file_name().and_then(|s| s.to_str()) == Some(QWEN)
        && [
            (path.to_path_buf(), 17_301_864_544u64),
            (dir.join(TABLE), 11_520_258_240),
            (dir.join(DRAFT).join("model.safetensors"), 790_326_328),
        ]
        .iter()
        .all(|(file, len)| {
            file.metadata()
                .is_ok_and(|m| m.is_file() && m.len() == *len)
        })
        && dir.join(DRAFT).join("config.json").is_file()
        && backend(QWEN).is_ok()
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) use service::shutdown;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) use service::{forget, generate};
