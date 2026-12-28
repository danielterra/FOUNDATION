use llama_cpp_2::model::{LlamaChatMessage, LlamaChatTemplate, LlamaModel};
use sha2::{Digest, Sha256};

/// The protocol is an artifact contract, independent of provider routing or the
/// display name of a model. A different protocol requires its own revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalChatProtocol {
    Gemma4V1 { supports_thinking: bool },
}

impl LocalChatProtocol {
    pub(crate) fn supports_thinking(self) -> bool {
        match self {
            Self::Gemma4V1 { supports_thinking } => supports_thinking,
        }
    }

    pub(super) fn validate_architecture(self, architecture: &str) -> Result<(), String> {
        match self {
            Self::Gemma4V1 { .. } if architecture == "gemma4" => Ok(()),
            _ => Err("The GGUF architecture is incompatible with the configured chat protocol.".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProtocolCacheIdentity {
    protocol: LocalChatProtocol,
    template_sha256: [u8; 32],
    bos: i32,
    eos: i32,
    native: Option<String>,
}

impl ProtocolCacheIdentity {
    pub(super) fn new(protocol: LocalChatProtocol, template: &[u8], bos: i32, eos: i32) -> Self {
        Self {
            protocol,
            template_sha256: Sha256::digest(template).into(),
            bos,
            eos,
            native: None,
        }
    }
    pub(super) fn with_native(mut self, identity: String) -> Self {
        self.native = Some(identity);
        self
    }
}

pub(super) struct LoadedChatProtocol {
    pub template: LlamaChatTemplate,
    pub cache_identity: ProtocolCacheIdentity,
}

impl LoadedChatProtocol {
    // @story foundation:UserStory_1776021428165
    // @ac foundation:AcceptanceCriterion_1798481195372
    pub(super) fn load(model: &LlamaModel, protocol: LocalChatProtocol) -> Result<Self, String> {
        let architecture = model
            .meta_val_str("general.architecture")
            .map_err(|_| "The GGUF has no readable chat architecture.")?;
        protocol.validate_architecture(&architecture)?;

        let probe = [LlamaChatMessage::new("user".into(), "hi".into())
            .map_err(|error| format!("Failed to create local template probe: {error}"))?];
        let template = match model.chat_template(None) {
            Ok(template) if model.apply_chat_template(&template, &probe, true).is_ok() => template,
            // Preserve the existing Gemma renderer for verified Gemma artifacts
            // whose structured Jinja template is not accepted by this C API.
            _ => match protocol {
                LocalChatProtocol::Gemma4V1 { .. } => LlamaChatTemplate::new("gemma")
                    .map_err(|_| "The Gemma compatibility template is unavailable.")?,
            },
        };
        let vocab = model.vocab();
        Ok(Self {
            cache_identity: ProtocolCacheIdentity::new(
                protocol,
                template.as_c_str().to_bytes(),
                vocab.bos().0,
                vocab.eos().0,
            ),
            template,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_configured_protocol_validates_the_model_family() {
        let protocol = LocalChatProtocol::Gemma4V1 { supports_thinking: true };
        assert!(protocol.validate_architecture("gemma4").is_ok());
        assert!(protocol.validate_architecture("qwen35").is_err());
        assert!(protocol.validate_architecture("").is_err());
    }

    #[test]
    fn cache_identity_changes_when_template_tokens_or_protocol_change() {
        let name = LocalChatProtocol::Gemma4V1 { supports_thinking: true };
        let key = ProtocolCacheIdentity::new(name, b"gemma", 2, 106);
        assert_eq!(key, ProtocolCacheIdentity::new(name, b"gemma", 2, 106));
        assert_ne!(key, ProtocolCacheIdentity::new(name, b"native", 2, 106));
        assert_ne!(key, ProtocolCacheIdentity::new(name, b"gemma", 2, 104));
        let other = LocalChatProtocol::Gemma4V1 { supports_thinking: false };
        assert_ne!(key, ProtocolCacheIdentity::new(other, b"gemma", 2, 106));
    }
}
