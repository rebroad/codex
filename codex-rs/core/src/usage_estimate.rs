use codex_protocol::models::ResponseItem;
use serde_json::Value;

// First-party usage attribution over 400 encrypted reasoning items fit about
// 12.6 encoded bytes per token after a roughly 4 KB per-item envelope.
const ENCRYPTED_REASONING_OVERHEAD_BYTES: usize = 4_000;
const ENCRYPTED_REASONING_BYTES_PER_TOKEN_NUMERATOR: usize = 63;
const ENCRYPTED_REASONING_BYTES_PER_TOKEN_DENOMINATOR: usize = 5;
// Matches the shared history estimate's 7,373-byte standard image reservation.
const IMAGE_TOKEN_RESERVATION: usize = 1_844;

/// Estimate tokens from item content, excluding its JSON envelope and Codex-only metadata.
pub(crate) fn response_item_tokens(item: &ResponseItem) -> usize {
    if matches!(
        item,
        ResponseItem::Compaction { .. } | ResponseItem::ContextCompaction { .. }
    ) {
        return codex_guardian_context::estimate_input_tokens(item);
    }

    let Ok(value) = serde_json::to_value(item) else {
        return codex_guardian_context::estimate_input_tokens(item);
    };
    let encrypted_reasoning_tokens = encrypted_payload_tokens(&value);
    let image_count = input_image_count(&value);
    content_tokens(&value)
        .saturating_add(item_framing_tokens(&value))
        .saturating_add(encrypted_reasoning_tokens)
        .saturating_add(image_count.saturating_mul(IMAGE_TOKEN_RESERVATION))
}

fn item_framing_tokens(value: &Value) -> usize {
    1usize.saturating_add(usize::from(
        value.get("role").and_then(Value::as_str) == Some("assistant"),
    ))
}

fn content_tokens(value: &Value) -> usize {
    match value {
        Value::Array(values) => values
            .iter()
            .map(content_tokens)
            .fold(0usize, usize::saturating_add),
        Value::Object(object) => object
            .iter()
            .map(|(key, value)| {
                if key == "tools" {
                    return serialized_tokens(value, /*bytes_per_token*/ 4);
                }
                content_field_tokens(key, value)
            })
            .fold(0usize, usize::saturating_add),
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

fn content_field_tokens(key: &str, value: &Value) -> usize {
    match (key, value) {
        ("text" | "input" | "output" | "query" | "revised_prompt", Value::String(text)) => {
            text_content_tokens(text)
        }
        ("arguments", Value::String(arguments)) => arguments.len().div_ceil(2),
        ("name", Value::String(text)) => codex_utils_string::approx_token_count(text),
        ("arguments", value @ (Value::Array(_) | Value::Object(_))) => {
            serialized_tokens(value, /*bytes_per_token*/ 2)
        }
        (_, value) => content_tokens(value),
    }
}

fn text_content_tokens(text: &str) -> usize {
    let mut remaining = text;
    let mut tokens = 0usize;
    while let Some(image_start) = remaining.find("data:image/") {
        tokens = tokens.saturating_add(codex_utils_string::approx_token_count(
            &remaining[..image_start],
        ));
        let image = &remaining[image_start..];
        let Some(payload_start) = image.find(";base64,").map(|index| index + ";base64,".len())
        else {
            return tokens.saturating_add(codex_utils_string::approx_token_count(image));
        };
        tokens = tokens.saturating_add(IMAGE_TOKEN_RESERVATION);
        let payload = &image[payload_start..];
        let payload_end = payload
            .char_indices()
            .find_map(|(index, ch)| {
                (!ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '/' | '=' | '-' | '_'))
                    .then_some(index)
            })
            .unwrap_or(payload.len());
        if payload_end == 0 {
            return tokens.saturating_add(codex_utils_string::approx_token_count(image));
        }
        remaining = &payload[payload_end..];
    }
    tokens.saturating_add(codex_utils_string::approx_token_count(remaining))
}

fn serialized_tokens(value: &Value, bytes_per_token: usize) -> usize {
    serde_json::to_vec(value)
        .map(|serialized| serialized.len().div_ceil(bytes_per_token))
        .unwrap_or_default()
}

fn encrypted_payload_tokens(value: &Value) -> usize {
    match value {
        Value::Array(values) => values
            .iter()
            .map(encrypted_payload_tokens)
            .fold(0usize, usize::saturating_add),
        Value::Object(object) => {
            let encrypted_content = object
                .get("encrypted_content")
                .and_then(Value::as_str)
                .map(encrypted_reasoning_token_estimate)
                .unwrap_or_default();
            let encrypted_args = object
                .get("encrypted_function_args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(encrypted_reasoning_token_estimate)
                .fold(0usize, usize::saturating_add);
            object.values().map(encrypted_payload_tokens).fold(
                encrypted_content.saturating_add(encrypted_args),
                usize::saturating_add,
            )
        }
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => 0,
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
