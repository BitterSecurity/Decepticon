use serde_json::Value;

use crate::js;

/// Text of LangChain message content: a string, or a content-block array.
pub fn extract_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let joined: String = blocks.iter().map(block_text).collect();
            js::trim(&joined).into()
        }
        _ => String::new(),
    }
}

fn block_text(block: &Value) -> String {
    match block {
        Value::String(text) => text.clone(),
        _ => match block.get("text") {
            None | Some(Value::Null) => String::new(),
            Some(text) => js::string(text),
        },
    }
}

/// Remove the agent framework's internal `<result>` tags.
pub fn strip_result_tags(text: &str) -> String {
    js::trim(&text.replace("<result>", "").replace("</result>", "")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_and_reads_blocks() {
        assert_eq!(strip_result_tags(" <result>a</result> "), "a");
        let blocks = serde_json::json!(["a", {"type": "text", "text": "b "}, {"type": "x"}]);
        assert_eq!(extract_text(&blocks), "ab");
        assert_eq!(extract_text(&Value::Null), "");
    }
}
