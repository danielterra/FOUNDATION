use std::borrow::Cow;

const PREFIX: &str = "[[nova_emotion:";

// @story foundation:UserStory_1798491598748
// @ac foundation:AcceptanceCriterion_1798491596370
pub(super) const EMOTION_INSTRUCTION: &str = "\nFor a final answer only, you may add one last line of private display metadata: [[nova_emotion:neutral]]. Choose neutral, happy, sad, surprise, or love to suit the answer. Omit this line for tool calls.";

pub(super) fn extract_emotion(text: &str) -> (Cow<'_, str>, &'static str) {
    if !text.contains(PREFIX) {
        return (Cow::Borrowed(text), "neutral");
    }
    let mut emotion = "neutral";
    if text.matches(PREFIX).count() == 1 {
        if let Some(value) = text.lines().rev().find(|line| !line.trim().is_empty())
            .map(str::trim)
            .and_then(|line| line.strip_prefix(PREFIX))
            .and_then(|value| value.strip_suffix("]]"))
        {
            emotion = match value.trim() {
                "happy" => "happy",
                "sad" => "sad",
                "surprise" => "surprise",
                "love" => "love",
                _ => "neutral",
            };
        }
    }
    let mut clean = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let mut pending = line;
        while let Some((before, after)) = pending.split_once(PREFIX) {
            clean.push_str(before);
            pending = after.split_once("]]").map_or(
                if after.ends_with('\n') { "\n" } else { "" },
                |(_, remaining)| remaining,
            );
        }
        clean.push_str(pending);
    }
    (Cow::Owned(clean.trim_end().to_owned()), emotion)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_only_one_allowed_standalone_final_emotion() {
        assert_eq!(extract_emotion("Tudo pronto.\n[[nova_emotion:happy]]"), ("Tudo pronto.".into(), "happy"));
        assert_eq!(extract_emotion("Entendo.\n[[nova_emotion: sad]]\n"), ("Entendo.".into(), "sad"));
        assert_eq!(extract_emotion("Ok."), (Cow::Borrowed("Ok."), "neutral"));
        assert_eq!(extract_emotion("Pronto.\n[[nova_emotion:sleep]]"), ("Pronto.".into(), "neutral"));
        assert_eq!(extract_emotion("Pronto.[[nova_emotion:happy]] Texto."), ("Pronto. Texto.".into(), "neutral"));
        assert_eq!(extract_emotion("Pronto.\n[[nova_emotion:happy]]\n[[nova_emotion:sad]]"), ("Pronto.".into(), "neutral"));
        assert_eq!(extract_emotion("Pronto.\n[[nova_emotion:ha"), ("Pronto.".into(), "neutral"));
    }
}
