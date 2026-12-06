use codex_protocol::models::ResponseItem;
use serde_json::Value;

// First-party usage attribution over 400 encrypted reasoning items fit about
// 12.6 encoded bytes per token after a roughly 4 KB per-item envelope.
const ENCRYPTED_REASONING_OVERHEAD_BYTES: usize = 4_000;
const ENCRYPTED_REASONING_BYTES_PER_TOKEN_NUMERATOR: usize = 63;
const ENCRYPTED_REASONING_BYTES_PER_TOKEN_DENOMINATOR: usize = 5;
const IMAGE_TOKEN_RESERVATION: usize = 10_000;

/// Estimate tokens from model-visible content, excluding Codex-only metadata
/// and treating encrypted reasoning as an opaque token stream rather than text.
pub(crate) fn response_item_tokens(item: &ResponseItem) -> usize {
    if matches!(
        item,
        ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. }
    ) {
        return codex_guardian_context::estimate_input_tokens(item);
    }

    let Ok(mut value) = serde_json::to_value(item) else {
        return codex_guardian_context::estimate_input_tokens(item);
    };
    let encrypted_reasoning_tokens = sanitize_item(&mut value, /*root*/ true);
    let image_count = input_image_count(&value);
    let Ok(sanitized_item) = serde_json::from_value::<ResponseItem>(value) else {
        return codex_guardian_context::estimate_input_tokens(item);
    };

    let image_tokens = if matches!(item, ResponseItem::Message { .. }) {
        // The shared estimator already reserves the image patch budget for
        // message content while accounting for the cleaned wire framing.
        0
    } else {
        image_count.saturating_mul(IMAGE_TOKEN_RESERVATION)
    };
    codex_guardian_context::estimate_input_tokens(&sanitized_item)
        .saturating_add(encrypted_reasoning_tokens)
        .saturating_add(image_tokens)
}

fn sanitize_item(value: &mut Value, root: bool) -> usize {
    match value {
        Value::Array(values) => values
            .iter_mut()
            .map(|value| sanitize_item(value, /*root*/ false))
            .fold(0usize, usize::saturating_add),
        Value::Object(object) => {
            let mut opaque_tokens = 0usize;
            if root {
                for key in [
                    "id",
                    "call_id",
                    "status",
                    "internal_chat_message_metadata_passthrough",
                ] {
                    object.remove(key);
                }
                if let Some(Value::Array(encrypted_args)) = object.remove("encrypted_function_args")
                {
                    opaque_tokens = encrypted_args
                        .iter()
                        .filter_map(Value::as_str)
                        .map(encrypted_reasoning_token_estimate)
                        .fold(opaque_tokens, usize::saturating_add);
                }
            }
            if let Some(Value::String(encrypted)) = object.remove("encrypted_content") {
                opaque_tokens =
                    opaque_tokens.saturating_add(encrypted_reasoning_token_estimate(&encrypted));
            }
            if let Some(Value::String(image_url)) = object.get_mut("image_url") {
                *image_url = "data:image/png;base64,".to_string();
            }
            for value in object.values_mut() {
                opaque_tokens =
                    opaque_tokens.saturating_add(sanitize_item(value, /*root*/ false));
            }
            opaque_tokens
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
    }
}

fn encrypted_reasoning_token_estimate(encoded: &str) -> usize {
    encoded
        .len()
        .saturating_sub(ENCRYPTED_REASONING_OVERHEAD_BYTES)
        .saturating_mul(ENCRYPTED_REASONING_BYTES_PER_TOKEN_DENOMINATOR)
        .div_ceil(ENCRYPTED_REASONING_BYTES_PER_TOKEN_NUMERATOR)
}

fn input_image_count(value: &Value) -> usize {
    match value {
        Value::Array(values) => values
            .iter()
            .map(input_image_count)
            .fold(0usize, usize::saturating_add),
        Value::Object(object) => {
            usize::from(object.get("type").and_then(Value::as_str) == Some("input_image"))
                .saturating_add(
                    object
                        .values()
                        .map(input_image_count)
                        .fold(0usize, usize::saturating_add),
                )
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => 0,
    }
}

#[cfg(test)]
#[path = "usage_estimate_tests.rs"]
mod tests;
