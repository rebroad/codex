//! Model-family presentation at constrained sizes and with configured list bindings.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn model_picker_compact_hint_and_actions_follow_configured_bindings() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(Some("gpt-5.5")).await;
    let mut keymap = crate::keymap::RuntimeKeymap::defaults();
    keymap.list.accept = vec![key_hint::plain(KeyCode::F(3))];
    keymap.list.cancel = vec![key_hint::plain(KeyCode::F(2))];
    chat.bottom_pane.set_keymap_bindings(&keymap);
    chat.open_all_models_popup();
    let popup = render_bottom_popup(&chat, /*width*/ 40);
    assert_eq!(popup.lines().last().unwrap().trim(), "f3 select · f2 back");
    chat.handle_key_event(KeyEvent::from(KeyCode::F(3)));
    assert_matches!(rx.try_recv(), Ok(AppEvent::OpenReasoningPopup { .. }));
    chat.handle_key_event(KeyEvent::from(KeyCode::F(2)));
    assert!(chat.no_modal_or_popup_active());
}

#[tokio::test]
async fn model_picker_selection_carries_the_model_provider() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(Some("gpt-5.5")).await;
    let mut preset = get_available_model(&chat, "gpt-5.5");
    preset.model = "chatgpt-window-model".into();
    preset.provider_id = Some("chatgpt-window".into());
    preset.provider_name = Some("ChatGPT Window".into());
    preset.default_reasoning_effort = ReasoningEffortConfig::Low;
    preset.supported_reasoning_efforts = vec![ReasoningEffortPreset {
        effort: ReasoningEffortConfig::Low,
        description: "Low effort".into(),
    }];

    chat.open_model_popup_with_presets(vec![preset]);
    chat.handle_key_event(KeyEvent::from(KeyCode::Enter));
    let model = assert_matches!(rx.try_recv(), Ok(AppEvent::OpenReasoningPopup { model }) => model);
    chat.open_reasoning_popup(model);

    assert_matches!(
        rx.try_recv(),
        Ok(AppEvent::UpdateModelProvider { model, provider_id })
            if model == "chatgpt-window-model" && provider_id.as_deref() == Some("chatgpt-window")
    );
}
