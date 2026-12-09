use super::*;
use codex_protocol::items::AgentMessageContent;
use codex_protocol::items::AgentMessageItem;
use codex_protocol::items::TurnItem;
use codex_protocol::models::MessagePhase;
use codex_protocol::protocol::ItemCompletedEvent;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::Mutex;
use tokio::sync::mpsc;

struct TestRuntime {
    events: Mutex<mpsc::UnboundedReceiver<Event>>,
    interrupted: AtomicBool,
}

impl ReviewerRuntime for TestRuntime {
    async fn submit_turn(&self, _request: TurnInputRequest) -> anyhow::Result<TurnInputSubmission> {
        unreachable!("test only waits for an already submitted turn")
    }

    async fn next_event(&self) -> anyhow::Result<Event> {
        self.events
            .lock()
            .await
            .recv()
            .await
            .ok_or_else(|| anyhow!("event stream closed"))
    }

    async fn admit_context(&self, _event: &Event) {}

    async fn interrupt(&self) -> anyhow::Result<()> {
        self.interrupted.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn retry_at(&self, _turn_id: &str) -> Option<Instant> {
        None
    }
}

#[tokio::test]
async fn completed_final_assessment_does_not_wait_for_turn_complete() {
    let (tx, rx) = mpsc::unbounded_channel();
    let runtime = TestRuntime {
        events: Mutex::new(rx),
        interrupted: AtomicBool::new(false),
    };
    let assessment = r#"{"outcome":"allow"}"#;
    tx.send(Event {
        id: "review-turn".to_string(),
        msg: EventMsg::ItemCompleted(ItemCompletedEvent {
            thread_id: codex_protocol::ThreadId::new(),
            turn_id: "review-turn".to_string(),
            item: TurnItem::AgentMessage(AgentMessageItem {
                id: "assessment".to_string(),
                content: vec![AgentMessageContent::Text {
                    text: assessment.to_string(),
                }],
                phase: Some(MessagePhase::FinalAnswer),
                memory_citation: None,
                delivery: None,
                questions: None,
            }),
            started_at_ms: None,
            completed_at_ms: 0,
        }),
    })
    .expect("queue final assessment");

    let mut analytics = GuardianReviewAnalyticsResult::without_session();
    let result = wait_for_guardian_review(
        &runtime,
        "review-turn",
        GuardianReviewDeadline::new(Duration::from_secs(30)),
        None,
        &mut analytics,
    )
    .await;

    assert!(matches!(
        result.outcome,
        GuardianReviewSessionOutcome::Completed(Ok(Some(message))) if message == assessment
    ));
    assert_eq!(result.disposition, SessionDisposition::Discard);
    assert!(!result.turn_completed);
    assert!(runtime.interrupted.load(Ordering::SeqCst));
}
