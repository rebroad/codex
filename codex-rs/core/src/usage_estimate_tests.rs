use super::response_item_tokens;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use pretty_assertions::assert_eq;
use serde_json::json;

fn reasoning_item(encrypted_content: Option<String>) -> ResponseItem {
    serde_json::from_value(json!({
        "type": "reasoning",
        "summary": [{ "type": "summary_text", "text": "visible summary" }],
        "encrypted_content": encrypted_content,
    }))
    .expect("valid reasoning item")
}

#[test]
fn opaque_reasoning_payload_is_estimated_as_compact_tokens() {
    let visible_only = reasoning_item(None);
    let with_opaque_payload = reasoning_item(Some("x".repeat(10_424)));

    assert_eq!(
        response_item_tokens(&with_opaque_payload),
        response_item_tokens(&visible_only) + 510
    );
}

#[test]
fn visible_reasoning_summary_contributes_to_token_estimate() {
    let visible_summary = reasoning_item(None);
    let no_summary: ResponseItem = serde_json::from_value(json!({
        "type": "reasoning",
        "summary": [],
        "encrypted_content": null,
    }))
    .expect("valid reasoning item");

    assert!(response_item_tokens(&visible_summary) > response_item_tokens(&no_summary));
}

#[test]
fn inline_image_estimate_ignores_base64_payload_size() {
    let image = |payload: &str| ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputImage {
            image: ImageReference::Inline {
                image_url: format!("data:image/png;base64,{payload}"),
            },
            detail: None,
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    };

    assert_eq!(
        response_item_tokens(&image("AAAA")),
        response_item_tokens(&image(&"A".repeat(200_000)))
    );
}

#[test]
fn plain_message_estimate_counts_content_without_json_envelope() {
    let input: ResponseItem = serde_json::from_value(json!({
        "type": "message",
        "role": "user",
        "content": [{ "type": "input_text", "text": "Reply exactly: usage probe received" }],
    }))
    .expect("valid input message");
    let output: ResponseItem = serde_json::from_value(json!({
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": "usage probe received" }],
    }))
    .expect("valid output message");

    assert_eq!(response_item_tokens(&input), 10);
    assert_eq!(response_item_tokens(&output), 7);
}

#[test]
fn embedded_image_data_is_not_counted_as_text() {
    let short: ResponseItem = serde_json::from_value(json!({
        "type": "custom_tool_call_output",
        "call_id": "screenshot",
        "output": [{ "type": "input_text", "text": "Screenshot: data:image/png;base64,AAAA" }],
    }))
    .expect("valid short image output");
    let long: ResponseItem = serde_json::from_value(json!({
        "type": "custom_tool_call_output",
        "call_id": "screenshot",
        "output": [{ "type": "input_text", "text": format!("Screenshot: data:image/png;base64,{}", "A".repeat(200_000)) }],
    }))
    .expect("valid long image output");

    assert_eq!(response_item_tokens(&long), response_item_tokens(&short));
}
