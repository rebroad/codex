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
