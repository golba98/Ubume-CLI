//! What one redraw of the main screen costs while an answer streams into a long conversation:
//! the finished half must not be rebuilt, copied or compared for it.

mod transcript_support;

use std::time::{Duration, Instant};

use transcript_support::{Owned, Player};
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::Platform;
use ubume_core::session::chat_lifecycle::{RunEventParams, complete_run_event, create_run_event};
use ubume_core::session::types::{AssistantEvent, TimelineEvent, UiState, UserPromptEvent};

fn turn(id: i64, answer: &str, finished: bool) -> Vec<TimelineEvent> {
    let clock = ManualClock::new(100.0);
    let params = RunEventParams {
        id: id * 10 + 1,
        backend_id: "codex-subprocess".into(),
        backend_label: "Ubume".into(),
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::Linux),
        prompt: format!("task {id}"),
        turn_id: id,
        started_at_ms: Some(1.0),
        approved_plan: None,
        response_presentation: None,
    };
    let mut run = create_run_event(params, &clock);
    if finished {
        run = complete_run_event(run, Some(5.0), &clock);
    }
    let user = UserPromptEvent {
        id: id * 10,
        created_at: id as f64,
        prompt: format!("task {id}"),
        turn_id: id,
    };
    let reply = AssistantEvent {
        id: id * 10 + 2,
        created_at: id as f64,
        content: answer.to_string(),
        content_chunks: Vec::new(),
        turn_id: id,
    };
    vec![
        TimelineEvent::User(user),
        TimelineEvent::Run(Box::new(run)),
        TimelineEvent::Assistant(reply),
    ]
}

/// The fastest of many redraws while the answer after `turns` finished turns grows.
fn redraw(turns: i64) -> Duration {
    let answer = "A line of the answer that says something.\n\n".repeat(60);
    let props = serde_json::json!({
        "cols": 100, "rows": 30, "staticEvents": [], "activeEvents": [], "ui": {"kind": "IDLE"},
    });
    let mut owned = Owned::decode(&props, &[], &serde_json::Value::Null);
    owned.static_events = (1..=turns).flat_map(|id| turn(id, &answer, true)).collect();
    let running = turns + 1;
    owned.ui = UiState::Responding { turn_id: running };
    let mut player = Player::new();
    let start = Instant::now();
    player.show(&owned);
    println!("first draw after {turns} turns: {:?}", start.elapsed());
    player.play(&owned);
    (0..20)
        .map(|step| {
            owned.active_events = turn(running, &"Words that arrive. ".repeat(step + 1), false);
            let start = Instant::now();
            player.show(&owned);
            start.elapsed()
        })
        .min()
        .expect("redraws")
}

#[test]
fn a_redraw_costs_the_same_in_a_long_conversation() {
    let short = redraw(10);
    let long = redraw(2_000);
    println!("10 turns: {short:?}, 2000 turns: {long:?}");
    assert!(
        long < short * 4,
        "{short:?} after 10 turns, {long:?} after 2,000"
    );
}
