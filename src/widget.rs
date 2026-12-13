use super::{
    i18n_key, now_unix_ms, remaining_ms_at, toggle_pause_timer, with_state, SharedState,
    TimerPlugin,
};
use wox_plugin::{
    Context, GetWidgetSnapshotsOption, GetWidgetSnapshotsResult, PluginResult,
    RunWidgetActionOption, RunWidgetActionResult, WidgetAction, WidgetClock, WidgetEmptyState,
    WidgetSnapshot, WoxApi,
};

const ID: &str = "next-timer";

// A paused timer has no deadline. Show it when no running timer remains.
fn next_timer_card(state: &SharedState, now: i64) -> WidgetSnapshot {
    let timer = state
        .timers
        .values()
        .filter(|timer| timer.paused || timer.deadline_unix_ms > now)
        .min_by_key(|timer| (timer.paused, remaining_ms_at(timer, now), &timer.id));
    let Some(timer) = timer else {
        return WidgetSnapshot {
            empty_state: Some(WidgetEmptyState {
                title: i18n_key("no_timers"),
                ..Default::default()
            }),
            ..Default::default()
        };
    };
    let verb = if timer.paused { "resume" } else { "pause" };
    let label = if timer.note.is_empty() {
        &timer.duration_label
    } else {
        &timer.note
    };
    WidgetSnapshot {
        timer: Some(WidgetClock {
            elapsed_ms: timer
                .duration_ms
                .saturating_sub(remaining_ms_at(timer, now))
                .max(0),
            duration_ms: Some(timer.duration_ms),
            observed_at_ms: Some(now),
            running: Some(!timer.paused),
            countdown: Some(true),
            subtitle: Some(label.clone()),
            ..Default::default()
        }),
        actions: Some(vec![WidgetAction {
            id: format!("{verb}/{}", timer.id),
            title: i18n_key(&format!("action_{verb}")),
            ..Default::default()
        }]),
        ..Default::default()
    }
}

pub(super) fn snapshots(
    plugin: &TimerPlugin,
    _ctx: &Context,
    _api: &WoxApi,
    option: GetWidgetSnapshotsOption,
) -> PluginResult<GetWidgetSnapshotsResult> {
    let card = with_state(&plugin.state, |s| next_timer_card(s, now_unix_ms()));
    Ok(GetWidgetSnapshotsResult {
        snapshots: option
            .instances
            .into_iter()
            .filter(|r| r.widget_id == ID)
            .map(|r| WidgetSnapshot {
                instance_id: r.instance_id,
                ..card.clone()
            })
            .collect(),
    })
}

pub(super) fn widget_action(
    plugin: &TimerPlugin,
    ctx: &Context,
    api: &WoxApi,
    option: RunWidgetActionOption,
) -> PluginResult<RunWidgetActionResult> {
    let success = option.widget_id == ID
        && match option.action_id.split_once('/') {
            Some(("pause", id)) => toggle_pause_timer(ctx, api, &plugin.state, id, Some(false)),
            Some(("resume", id)) => toggle_pause_timer(ctx, api, &plugin.state, id, Some(true)),
            _ => false,
        };
    Ok(RunWidgetActionResult { success })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Timer;
    #[test]
    fn ignores_expired_and_prefers_running_then_paused() {
        let mut state = SharedState::default();
        for (id, deadline, paused) in [
            ("expired", 100, false),
            ("short", 102, false),
            ("long", 110, false),
            ("paused", 0, true),
        ] {
            state.timers.insert(
                id.into(),
                Timer {
                    id: id.into(),
                    duration_label: "30s".into(),
                    note: id.into(),
                    duration_ms: 30,
                    deadline_unix_ms: deadline,
                    remaining_ms: 1,
                    paused,
                },
            );
        }
        let card = next_timer_card(&state, 101);
        assert_eq!(card.actions.unwrap()[0].id, "pause/short");
        assert_eq!(card.timer.unwrap().elapsed_ms, 29);
        let card = next_timer_card(&state, 111);
        assert_eq!(card.actions.unwrap()[0].id, "resume/paused");
        assert_eq!(card.timer.unwrap().running, Some(false));
    }
}
