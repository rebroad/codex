use super::super::StatusIndicator;
use super::super::StatusIndicatorWidget;
use super::super::StatusTimer;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use pretty_assertions::assert_eq;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use std::time::Duration;
use std::time::Instant;
use tokio::sync::mpsc::unbounded_channel;

#[test]
fn increments_poll_count_once_when_tool_wait_countdown_expires() {
    let (tx, _rx) = unbounded_channel::<AppEvent>();
    let mut row = StatusIndicatorWidget::new(
        AppEventSender::new(tx),
        crate::tui::FrameRequester::test_dummy(),
        /*animations_enabled*/ false,
        Default::default(),
    );
    let baseline = Instant::now();
    row.set_waiting_at(
        String::from("Waiting for tool"),
        Duration::from_secs(10),
        baseline,
    );
    let timer = StatusTimer::default();

    {
        let status = StatusIndicator {
            row: &row,
            timer: &timer,
        };
        let _ = status.lines_at(80, baseline + Duration::from_secs(9));
        assert_eq!(row.poll_count(), 0);
    }

    let mut terminal = Terminal::new(TestBackend::new(80, 1)).expect("terminal");
    terminal
        .draw(|frame| {
            StatusIndicator {
                row: &row,
                timer: &timer,
            }
            .render_at(
                frame.area(),
                frame.buffer_mut(),
                baseline + Duration::from_secs(10),
            )
        })
        .expect("draw");
    insta::assert_snapshot!(terminal.backend());
    assert_eq!(row.poll_count(), 1);
    let _ = StatusIndicator {
        row: &row,
        timer: &timer,
    }
    .lines_at(80, baseline + Duration::from_secs(11));
    assert_eq!(row.poll_count(), 1);

    row.set_waiting_at(
        String::from("Awaiting AI response"),
        Duration::from_secs(60),
        baseline + Duration::from_secs(11),
    );
    row.set_waiting_at(
        String::from("Wait for 2 tools"),
        Duration::from_secs(5),
        baseline + Duration::from_secs(12),
    );
    let _ = StatusIndicator {
        row: &row,
        timer: &timer,
    }
    .lines_at(80, baseline + Duration::from_secs(17));
    assert_eq!(row.poll_count(), 2);
}
