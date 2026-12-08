use super::GuardianReviewDeadline;
use std::time::Duration;

#[tokio::test]
async fn backend_activity_resets_guardian_silence_deadline() {
    let deadline = GuardianReviewDeadline::new(Duration::from_millis(100));
    let expiry_deadline = deadline.clone();
    let mut expiry = tokio::spawn(async move { expiry_deadline.expired().await });

    tokio::time::sleep(Duration::from_millis(60)).await;
    deadline.record_backend_activity().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(60), &mut expiry)
            .await
            .is_err()
    );

    tokio::time::timeout(Duration::from_millis(100), expiry)
        .await
        .expect("silence deadline should expire")
        .expect("deadline task should complete");
}
