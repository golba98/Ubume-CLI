//! The reference's `staticTranscriptCache.test.ts`: the incremental cache builds exactly what
//! one batched measurement builds, rebuilds only what changed, drops entries of vanished
//! items, never caches a running turn and keeps a bounded number of turns' rows while the list
//! of items never shrinks.

use std::time::Instant;

use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::session::chat_lifecycle::{
    RunEventParams, complete_run_event, create_run_event, upsert_run_tool_activity,
};
use ubume_core::session::types::{RunToolActivity, TimelineEvent, ToolStatus, UserPromptEvent};
use ubume_json::Tri;
use ubume_ui::rows::StaticItem;
use ubume_ui::timeline::static_transcript_cache::{
    MAX_RETAINED_STATIC_TURNS, StaticTranscriptBuildOptions, StaticTranscriptCache,
};
use ubume_ui::timeline::timeline_items::{
    TimelineItem, build_static_render_items, build_timeline_items,
};
use ubume_ui::timeline::timeline_measure::{
    RenderTimelineItem, TimelineBuildOptions, TimelineMeasureCaches, build_native_transcript_parts,
};

fn options() -> StaticTranscriptBuildOptions {
    StaticTranscriptBuildOptions {
        total_width: 100,
        verbose_mode: false,
        workspace_root: Some("/workspace/ubume".to_string()),
    }
}

fn env() -> Env {
    Env::new(Platform::Linux)
}

fn run_params(id: i64, prompt: &str, turn_id: i64, started: Option<f64>) -> RunEventParams {
    RunEventParams {
        id,
        backend_id: "codex-subprocess".into(),
        backend_label: "Ubume".into(),
        runtime: resolve_runtime_config(&default_runtime_config(), Platform::Linux),
        prompt: prompt.into(),
        turn_id,
        started_at_ms: started,
        approved_plan: None,
        response_presentation: None,
    }
}

fn finalized_turn(turn_id: i64) -> Vec<TimelineEvent> {
    let clock = ManualClock::new(100.0);
    let user = UserPromptEvent {
        id: turn_id * 10,
        created_at: turn_id as f64,
        prompt: format!("task {turn_id}"),
        turn_id,
    };
    let mut run = create_run_event(
        run_params(
            turn_id * 10 + 1,
            &format!("task {turn_id}"),
            turn_id,
            Some(turn_id as f64),
        ),
        &clock,
    );
    run = upsert_run_tool_activity(
        run,
        &RunToolActivity {
            authorization: None,
            id: format!("tool-{turn_id}"),
            command: format!("cat file-{turn_id}.txt"),
            status: ToolStatus::Completed,
            started_at: turn_id as f64,
            completed_at: Tri::Value(turn_id as f64 + 1.0),
            summary: Tri::Absent,
            output: None,
            output_truncated: None,
            stream_seq: None,
            details: Default::default(),
        },
    );
    run = complete_run_event(run, Some(5.0), &clock);
    vec![TimelineEvent::User(user), TimelineEvent::Run(Box::new(run))]
}

fn finalized_turns(count: i64) -> Vec<TimelineEvent> {
    (1..=count).flat_map(finalized_turn).collect()
}

fn render_items(events: &[TimelineEvent]) -> Vec<RenderTimelineItem> {
    let items = build_timeline_items(events);
    let turn_ids: Vec<i64> = items
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Turn(turn) => Some(turn.turn_id),
            TimelineItem::Event(_) => None,
        })
        .collect();
    build_static_render_items(&items, &turn_ids, None, None, None)
}

fn batched(
    items: &[RenderTimelineItem],
    options: &StaticTranscriptBuildOptions,
) -> Vec<StaticItem> {
    let mut caches = TimelineMeasureCaches::new();
    build_native_transcript_parts(
        items,
        &TimelineBuildOptions {
            total_width: options.total_width,
            verbose_mode: options.verbose_mode,
            debug_label: Some("test"),
            workspace_root: options.workspace_root.as_deref(),
        },
        &mut caches,
        &env(),
    )
    .expect("batched build")
    .static_items
}

fn build(
    cache: &mut StaticTranscriptCache,
    items: &[RenderTimelineItem],
    options: &StaticTranscriptBuildOptions,
) -> ubume_ui::timeline::static_transcript_cache::StaticTranscriptBuild {
    cache
        .build(
            items,
            options,
            None,
            &mut TimelineMeasureCaches::new(),
            &env(),
        )
        .expect("incremental build")
}

#[test]
fn builds_byte_identical_rows_to_the_batched_native_build() {
    let items = render_items(&finalized_turns(5));
    let mut cache = StaticTranscriptCache::new();
    let incremental = build(&mut cache, &items, &options());
    assert_eq!(incremental.static_items, batched(&items, &options()));
    let mut caches = TimelineMeasureCaches::new();
    let whole = build_native_transcript_parts(
        &items,
        &TimelineBuildOptions {
            total_width: 100,
            verbose_mode: false,
            debug_label: Some("test"),
            workspace_root: Some("/workspace/ubume"),
        },
        &mut caches,
        &env(),
    )
    .expect("batched build");
    assert_eq!(incremental.live_rows, whole.live_rows);
}

#[test]
fn reuses_cached_rows_for_unchanged_finalized_turns() {
    let events = finalized_turns(30);
    let mut cache = StaticTranscriptCache::new();
    build(&mut cache, &render_items(&events), &options());
    cache.reset_turn_builds();
    let second = build(&mut cache, &render_items(&events), &options());
    assert_eq!(
        cache.turn_builds(),
        0,
        "identical events must not rebuild any turn"
    );
    assert_eq!(second.static_items.len(), 30 * 4);

    // Appending a turn: the new turn builds, and the previous last turn flips recent -> dim.
    let mut grown = events.clone();
    grown.extend(finalized_turn(31));
    cache.reset_turn_builds();
    let third = build(&mut cache, &render_items(&grown), &options());
    assert!(
        cache.turn_builds() <= 2,
        "expected <= 2 rebuilds, got {}",
        cache.turn_builds()
    );
    assert_eq!(
        third.static_items,
        batched(&render_items(&grown), &options())
    );
}

#[test]
fn drops_the_cache_when_width_verbose_mode_or_workspace_root_changes() {
    let events = finalized_turns(3);
    let mut cache = StaticTranscriptCache::new();
    build(&mut cache, &render_items(&events), &options());
    assert_eq!(cache.entry_count(), 3);

    cache.reset_turn_builds();
    let narrow = StaticTranscriptBuildOptions {
        total_width: 80,
        ..options()
    };
    build(&mut cache, &render_items(&events), &narrow);
    assert_eq!(cache.turn_builds(), 3);
    assert_eq!(cache.entry_count(), 3);

    cache.reset_turn_builds();
    let verbose = StaticTranscriptBuildOptions {
        verbose_mode: true,
        ..narrow.clone()
    };
    build(&mut cache, &render_items(&events), &verbose);
    assert_eq!(cache.turn_builds(), 3);

    cache.reset_turn_builds();
    let moved = StaticTranscriptBuildOptions {
        workspace_root: Some("/elsewhere".to_string()),
        ..verbose
    };
    build(&mut cache, &render_items(&events), &moved);
    assert_eq!(cache.turn_builds(), 3);
}

#[test]
fn prunes_cache_entries_for_items_that_disappeared() {
    let events = finalized_turns(4);
    let mut cache = StaticTranscriptCache::new();
    build(&mut cache, &render_items(&events), &options());
    assert_eq!(cache.entry_count(), 4);
    // The reference slices four events, which is two turns.
    build(&mut cache, &render_items(&events[..4]), &options());
    assert_eq!(cache.entry_count(), 2);
}

#[test]
fn does_not_cache_a_turn_that_is_still_running() {
    let mut events = finalized_turns(2);
    events.push(TimelineEvent::User(UserPromptEvent {
        id: 900,
        created_at: 9.0,
        prompt: "live".into(),
        turn_id: 90,
    }));
    events.push(TimelineEvent::Run(Box::new(create_run_event(
        run_params(901, "live", 90, None),
        &ManualClock::new(100.0),
    ))));
    let mut cache = StaticTranscriptCache::new();
    let parts = build(&mut cache, &render_items(&events), &options());
    assert_eq!(cache.entry_count(), 2);
    assert!(
        !parts.live_rows.is_empty(),
        "a running turn's rows stay live"
    );
}

#[test]
fn retains_rows_only_for_the_newest_turns() {
    assert_eq!(MAX_RETAINED_STATIC_TURNS, 200);
    let trimmed = 50;
    let total = MAX_RETAINED_STATIC_TURNS + trimmed;
    let items = render_items(&finalized_turns(total as i64));
    let mut cache = StaticTranscriptCache::new();

    let windowed = build(&mut cache, &items, &options());
    let full = batched(&items, &options());
    let items_per_turn = full.len() / total;
    assert!(
        items_per_turn > 1,
        "a finalized turn produces several static items"
    );

    // A newly mounted transcript must print every historical turn once.
    assert_eq!(windowed.static_items, full);
    let subsequent = build(&mut cache, &items, &options());
    assert!(
        subsequent.static_items[..trimmed * items_per_turn]
            .iter()
            .all(|item| item.rows.is_empty())
    );
    let keys = |items: &[StaticItem]| {
        items
            .iter()
            .map(|item| item.key.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&subsequent.static_items), keys(&windowed.static_items));
    assert_eq!(cache.entry_count(), MAX_RETAINED_STATIC_TURNS);
}

#[test]
fn a_turn_leaving_the_retention_window_keeps_its_item_count() {
    let events = finalized_turns(MAX_RETAINED_STATIC_TURNS as i64);
    let mut cache = StaticTranscriptCache::new();
    let before = build(&mut cache, &render_items(&events), &options());
    let first_keys: Vec<String> = before.static_items[..4]
        .iter()
        .map(|i| i.key.clone())
        .collect();

    let mut grown = events.clone();
    grown.extend(finalized_turn(MAX_RETAINED_STATIC_TURNS as i64 + 1));
    let after = build(&mut cache, &render_items(&grown), &options());

    let keys = |items: &[StaticItem]| items[..4].iter().map(|i| i.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&after.static_items), first_keys);
    assert!(
        after.static_items[..4]
            .iter()
            .all(|item| item.rows.is_empty())
    );
    assert!(
        after.static_items.len() > before.static_items.len(),
        "appending a turn must grow the item list"
    );
    assert_eq!(cache.entry_count(), MAX_RETAINED_STATIC_TURNS);

    // Placeholder keys survive a generation change (a width resize).
    let narrow = StaticTranscriptBuildOptions {
        total_width: 80,
        ..options()
    };
    let resized = build(&mut cache, &render_items(&grown), &narrow);
    assert_eq!(keys(&resized.static_items), first_keys);
}

#[test]
fn a_keystroke_equivalent_rebuild_costs_no_turn_builds() {
    for size in [20, 400] {
        let events = finalized_turns(size);
        let mut cache = StaticTranscriptCache::new();
        build(&mut cache, &render_items(&events), &options());
        cache.reset_turn_builds();
        let started = Instant::now();
        build(&mut cache, &render_items(&events), &options());
        let elapsed = started.elapsed();
        assert_eq!(cache.turn_builds(), 0, "{size} turns: no rebuilds");
        // The reference allowed 250 ms for an optimized build; this runs unoptimized.
        assert!(
            elapsed.as_millis() < 5000,
            "{size} turns: cached pass took {elapsed:?}"
        );
    }
}
