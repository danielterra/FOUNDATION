// Remove Gemma turn framing from public text. Keep literal code and tool payloads intact.
pub(super) const GEMMA_STR_DELIM: &str = "<|\"|>";

#[derive(Default)]
pub(super) struct TurnFrames {
    pending: String,
    code: bool,
    tool_close: Option<&'static str>,
    tool_quoted: bool,
    json_escape: bool,
    role: bool,
}

impl TurnFrames {
    pub(super) fn feed(&mut self, piece: &str) -> String {
        const OPEN: &str = "<|turn>";
        const CLOSE: &str = "<turn|>";
        const TOOLS: &[(&str, &str)] = &[
            ("<|tool_call>", "<tool_call|>"),
            ("<tool_call>", "</tool_call>"),
        ];
        self.pending.push_str(piece);
        let mut out = String::new();
        let mut offset = 0;
        while offset < self.pending.len() {
            let rest = &self.pending[offset..];
            if self.role {
                const ROLES: &[&str] = &["model\n", "model\r\n"];
                if let Some(role) = ROLES.iter().find(|role| rest.starts_with(**role)) {
                    offset += role.len();
                    self.role = false;
                    continue;
                }
                if ROLES.iter().any(|role| role.starts_with(rest)) {
                    break;
                }
                self.role = false;
            }
            if let Some(close) = self.tool_close {
                if close == "<tool_call|>" {
                    // The native parser uses GEMMA_STR_DELIM around string values.
                    if rest.starts_with(GEMMA_STR_DELIM) {
                        out.push_str(GEMMA_STR_DELIM);
                        offset += GEMMA_STR_DELIM.len();
                        self.tool_quoted = !self.tool_quoted;
                        continue;
                    }
                    if GEMMA_STR_DELIM.starts_with(rest) {
                        break;
                    }
                } else {
                    // Legacy XML wrappers contain JSON strings with backslash escapes.
                    let ch = rest.chars().next().unwrap();
                    if self.json_escape {
                        self.json_escape = false;
                        out.push(ch);
                        offset += ch.len_utf8();
                        continue;
                    }
                    if self.tool_quoted && ch == '\\' {
                        self.json_escape = true;
                        out.push(ch);
                        offset += 1;
                        continue;
                    }
                    if ch == '"' {
                        self.tool_quoted = !self.tool_quoted;
                        out.push(ch);
                        offset += 1;
                        continue;
                    }
                }
                if !self.tool_quoted {
                    if rest.starts_with(close) {
                        out.push_str(close);
                        offset += close.len();
                        self.tool_close = None;
                        continue;
                    }
                    if close.starts_with(rest) {
                        break;
                    }
                }
            } else if !self.code && rest.starts_with('<') {
                if rest.starts_with(OPEN) {
                    offset += OPEN.len();
                    self.role = true;
                    continue;
                }
                if rest.starts_with(CLOSE) {
                    offset += CLOSE.len();
                    continue;
                }
                if let Some((open, close)) = TOOLS.iter().find(|(open, _)| rest.starts_with(open)) {
                    out.push_str(open);
                    offset += open.len();
                    self.tool_close = Some(close);
                    continue;
                }
                if OPEN.starts_with(rest)
                    || CLOSE.starts_with(rest)
                    || TOOLS.iter().any(|(open, _)| open.starts_with(rest))
                {
                    break;
                }
            }
            let ch = rest.chars().next().unwrap();
            if ch == '`' && self.tool_close.is_none() {
                self.code = !self.code;
            }
            out.push(ch);
            offset += ch.len_utf8();
        }
        self.pending.drain(..offset);
        out
    }

    pub(super) fn finish(&mut self) -> String {
        // A partial control delimiter at end of generation is not an answer.
        if !self.code
            && self.tool_close.is_none()
            && (self.pending.starts_with("<|tur") || self.pending.starts_with("<turn"))
        {
            self.pending.clear();
        }
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::TurnFrames;

    fn output(parts: &[&str]) -> String {
        let mut frames = TurnFrames::default();
        let mut result = String::new();
        for part in parts {
            result.push_str(&frames.feed(part));
        }
        result.push_str(&frames.finish());
        result
    }

    #[test]
    fn filters_whole_fragmented_and_truncated_turn_frames() {
        let raw = "<|turn>model\nResposta útil.<turn|>";
        for (split, _) in raw.char_indices() {
            assert_eq!(output(&[&raw[..split], &raw[split..]]), "Resposta útil.");
        }
        assert_eq!(output(&["<|turn>", "model\n", "<turn|>"]), "");
        assert_eq!(output(&["Resposta útil.<turn"]), "Resposta útil.");
        assert_eq!(output(&["<|tur"]), "");
    }

    #[test]
    fn preserves_closing_wrappers_inside_quoted_tool_arguments() {
        let native = r#"<|tool_call>call:speak{message:<|"|><tool_call|><|turn>model<turn|><|"|>}<tool_call|>"#;
        let xml = r#"<tool_call>{"message":"escaped \" quote </tool_call><|turn>model<turn|>"}</tool_call>"#;
        for raw in [native, xml] {
            let parts: Vec<&str> = raw
                .char_indices()
                .map(|(i, c)| &raw[i..i + c.len_utf8()])
                .collect();
            assert_eq!(output(&parts), raw);
            assert_eq!(output(&[raw, "<turn|>"]), raw);
        }
    }

    #[test]
    fn preserves_documentation_code_and_tool_payloads() {
        let raw = "Use `<|turn>` and `<turn|>`.\n```\n<|turn>model\n<turn|>\n```";
        assert_eq!(output(&[raw]), raw);
        let tool = r#"<|tool_call>call:speak{message:<|"|><|turn>model<turn|><|"|>}<tool_call|>"#;
        let parts: Vec<&str> = tool
            .char_indices()
            .map(|(i, c)| &tool[i..i + c.len_utf8()])
            .collect();
        assert_eq!(output(&parts), tool);
    }
}
