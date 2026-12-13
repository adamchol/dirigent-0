//! Request an asynchronous decision. Only the tool arguments carry the question text.
use super::{Tool, ToolCtx, ToolOutput};
use crate::provider::ToolSpec;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

pub(crate) struct AskUser;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Questions {
    questions: Vec<Question>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    question: String,
    #[serde(default)]
    options: Vec<Choice>,
    #[serde(default)]
    multiple: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    label: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    recommended: bool,
}

fn validate(input: Value) -> Result<(), &'static str> {
    let input: Questions = serde_json::from_value(input)
        .map_err(|_| "Expected questions with optional labeled choices")?;
    if !(1..=4).contains(&input.questions.len()) {
        return Err("Ask 1–4 questions");
    }
    for q in input.questions {
        if q.question.trim().is_empty() || q.question.len() > 2000 {
            return Err("Give each question 1–2000 bytes of text");
        }
        if q.options.len() > 8 || (q.multiple && q.options.is_empty()) {
            return Err("Give up to 8 options; multiple needs choices");
        }
        let mut labels = std::collections::HashSet::new();
        for c in &q.options {
            if c.label.trim().is_empty()
                || c.label.len() > 200
                || c.description.len() > 1000
                || !labels.insert(c.label.trim())
            {
                return Err(
                    "Use short, distinct, non-empty choice labels and concise descriptions",
                );
            }
        }
        if q.options.iter().filter(|c| c.recommended).count() > 1 {
            return Err("Recommend at most one option per question");
        }
    }
    Ok(())
}

#[async_trait]
impl Tool for AskUser {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name:"ask_user".into(),
            description:"Ask the owner 1–4 blocking questions together. Ends this turn; the answer comes later. Custom text and skipping are always available. Use options: [] for free text, multiple for checkboxes, recommended on at most one option. Never ask for secrets here.".into(),
            input_schema:json!({"type":"object","additionalProperties":false,"required":["questions"],"properties":{
                "questions":{"type":"array","minItems":1,"maxItems":4,"items":{"type":"object","additionalProperties":false,"required":["question"],"properties":{
                    "question":{"type":"string"},"multiple":{"type":"boolean"},"options":{"type":"array","maxItems":8,"items":{"type":"object","additionalProperties":false,"required":["label"],"properties":{
                        "label":{"type":"string"},"description":{"type":"string"},"recommended":{"type":"boolean"}
                    }}}
                }}}
            }})
        }
    }
    fn read_only(&self) -> bool {
        false
    }
    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        match validate(input) {
            Ok(()) => ToolOutput::ok("Asked the user. Their answers will arrive as a message."),
            Err(e) => ToolOutput::error(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn coder_can_only_request_a_secret_for_itself() {
        let (_dir, ctx) = crate::tools::testing::ctx();
        let tool = crate::tools::Registry::default_set()
            .get("request_secret")
            .unwrap();
        for (input, error) in [
            (json!({"name":"TOKEN", "why":"publish"}), false),
            (
                json!({"name":"TOKEN", "why":"publish", "session":"elsewhere"}),
                true,
            ),
            (json!({"name":"TOKEN", "why":" "}), true),
            (json!({"name":"BAD-NAME", "why":"publish"}), true),
        ] {
            assert_eq!(
                tool.call(input, &ctx, CancellationToken::new())
                    .await
                    .is_error,
                error
            );
        }
    }

    #[test]
    fn validates_questions_before_asking() {
        assert!(validate(json!({"questions":[{"question":"Where?"},{"question":"Which?","multiple":true,"options":[{"label":"A","recommended":true},{"label":"B"}]}]})).is_ok());
        for questions in [
            json!([]),
            json!([{"question":" "}]),
            json!([{"question":"Where?","multiple":true}]),
            json!([{"question":"Pick","options":[{"label":"A"},{"label":" A"}]}]),
            json!([{"question":"Pick","options":[{"label":"A","recommended":true},{"label":"B","recommended":true}]}]),
        ] {
            assert!(validate(json!({"questions":questions})).is_err());
        }
    }
}
