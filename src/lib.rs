mod action_icons;
mod widget;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use wox_plugin::types::{
    ClearAlarmOption, ContextData, CreateAlarmOption, CreateWindowOption, InitParams, LogLevel,
    PluginAlarm, Query, QueryResponse, QueryResult, QueryResultRestore, QueryResultTail,
    RefreshQueryParam, RestoreQueryResultRequest, SetSettingOption, ShowToastMsgOption,
    UpdatableResult, WindowCloseOption, WindowContent, WindowContentUpdateOption, WindowEventType,
    WindowOptions, WindowShowOption, WoxImage,
};
use wox_plugin::{
    export_wox_plugin, Context, InvokePluginToolHandlerOption, InvokePluginToolHandlerResult,
    PluginResult, WoxApi, WoxPlugin,
};

const MAX_DURATION_MS: i64 = 315_360_000_000;
const UI_TICK_ALARM_NAME: &str = "ui_tick";
const ACTIVE_TIMERS_KEY: &str = "activeTimers";
const COMPLETION_SOUND_KEY: &str = "completionSound";

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Timer {
    pub id: String,
    pub duration_label: String,
    pub note: String,
    pub duration_ms: i64,
    pub deadline_unix_ms: i64,
    pub remaining_ms: i64,
    pub paused: bool,
}

#[derive(Debug, Clone)]
struct PinnedWindow {
    window_id: String,
    sequence: u64,
    hovered: bool,
}

#[derive(Default)]
struct SharedState {
    platform: String,
    timers: HashMap<String, Timer>,
    windows: HashMap<String, PinnedWindow>,
    tracked: HashSet<String>,
    ui_tick_armed: bool,
}

pub struct TimerPlugin {
    state: Arc<Mutex<SharedState>>,
}

impl Default for TimerPlugin {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(SharedState::default())),
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn generate_id() -> String {
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = RandomState::new().build_hasher();
    h.write_i64(now_unix_ms());
    h.write_u64(seq);
    let a = h.finish();
    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(a ^ 0x9e37_79b9_7f4a_7c15);
    let b = h2.finish();
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (a >> 32) as u32,
        ((a >> 16) & 0xffff) as u16,
        (a & 0x0fff) as u16,
        0x8000 | ((b >> 48) & 0x3fff) as u16,
        b & 0xffff_ffff_ffff
    )
}

fn i18n_key(suffix: &str) -> String {
    format!("i18n:plugin_timer_{suffix}")
}

fn translation(ctx: &Context, api: &WoxApi, suffix: &str) -> String {
    api.get_translation(ctx, format!("plugin_timer_{suffix}"))
}

fn app_icon() -> WoxImage {
    WoxImage::relative_path("images/app.svg")
}

fn alarm_name(timer_id: &str) -> String {
    format!("timer:{timer_id}")
}

fn remaining_ms_at(timer: &Timer, now_ms: i64) -> i64 {
    if timer.paused {
        timer.remaining_ms.max(0)
    } else {
        (timer.deadline_unix_ms - now_ms).max(0)
    }
}

pub fn sound_path_for_selection(selection: &str) -> Option<&'static str> {
    match selection {
        "chime" => Some("sounds/chime.wav"),
        "double-tap" => Some("sounds/double-tap.wav"),
        "rising" => Some("sounds/rising.wav"),
        _ => None,
    }
}

pub fn parse_duration(input: &str) -> Option<(i64, String, String)> {
    let mut rest = input.trim();
    let mut duration_ms: i64 = 0;
    let mut parts: Vec<String> = Vec::new();

    loop {
        let trimmed = rest.trim_start();
        let bytes = trimmed.as_bytes();
        let mut num_end = 0;
        while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
            num_end += 1;
        }
        if num_end == 0 {
            break;
        }
        let value: i64 = trimmed[..num_end].parse().ok()?;
        let after_num = trimmed[num_end..].trim_start();
        let unit_char = after_num.chars().next()?;
        let unit_lower = unit_char.to_ascii_lowercase();
        let multiplier: i64 = match unit_lower {
            'h' => 3_600_000,
            'm' => 60_000,
            's' => 1_000,
            _ => break,
        };
        let add_ms = value.checked_mul(multiplier)?;
        duration_ms = duration_ms.checked_add(add_ms)?;
        if duration_ms > MAX_DURATION_MS {
            return None;
        }
        parts.push(format!("{value}{unit_lower}"));
        rest = &after_num[unit_char.len_utf8()..];
    }

    if duration_ms <= 0 || duration_ms > MAX_DURATION_MS || parts.is_empty() {
        return None;
    }

    Some((duration_ms, parts.join(" "), rest.trim().to_string()))
}

pub fn format_remaining(ms: i64) -> String {
    let total = (ms.max(0) + 500) / 1000;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn build_window_content(
    timer: &Timer,
    paused_label: &str,
    hovered: bool,
    now_ms: i64,
) -> String {
    let rem = remaining_ms_at(timer, now_ms);
    let elapsed = (timer.duration_ms - rem).clamp(0, timer.duration_ms);
    let format = if rem >= 3_600_000 { "HH:MM:SS" } else { "MM:SS" };
    let playback_id = format!("{}-{}", timer.id, timer.deadline_unix_ms);

    let mut note_parts = Vec::new();
    if !timer.note.is_empty() {
        note_parts.push(timer.note.as_str());
    }
    if timer.paused && !paused_label.is_empty() {
        note_parts.push(paused_label);
    }
    let note = note_parts.join(" · ");

    let mut column_children = vec![json!({
        "type": "timer",
        "key": "time",
        "props": {
            "direction": "down",
            "duration": timer.duration_ms,
            "elapsed": elapsed,
            "format": format,
            "running": !timer.paused,
            "paused": timer.paused,
            "playbackId": playback_id,
            "style": {
                "fontSize": 22,
                "fontWeight": "semibold",
                "color": "$text",
                "maxLines": 1,
                "textAlign": "center"
            }
        }
    })];

    if !note.is_empty() {
        column_children.push(json!({
            "type": "text",
            "key": "note",
            "props": {
                "text": note,
                "style": {
                    "fontSize": 11,
                    "color": "$textSecondary",
                    "maxLines": 1,
                    "textAlign": "center"
                }
            }
        }));
    }

    let mut stack_children = vec![json!({
        "type": "column",
        "props": {
            "style": {
                "left": 0,
                "right": 0,
                "top": 0,
                "bottom": 0,
                "padding": 8,
                "gap": 5,
                "alignItems": "center",
                "justifyContent": "center"
            }
        },
        "children": column_children
    })];

    if hovered {
        stack_children.push(json!({
            "type": "icon-button",
            "key": "close",
            "props": {
                "icon": "control.close",
                "iconColorMode": "tint",
                "label": i18n_key("action_unpin_from_desktop"),
                "onPress": { "$handler": "close" },
                "style": {
                    "right": 4,
                    "top": 4,
                    "width": 24,
                    "height": 24
                }
            }
        }));
    }

    json!({
        "version": 1,
        "root": {
            "type": "stack",
            "props": {
                "onHoverChange": { "$handler": "hover" },
                "style": {
                    "height": 76,
                    "backgroundColor": "$background"
                }
            },
            "children": stack_children
        }
    })
    .to_string()
}

fn with_state<R>(state: &Arc<Mutex<SharedState>>, f: impl FnOnce(&mut SharedState) -> R) -> R {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn primary_hotkey(state: &Arc<Mutex<SharedState>>) -> &'static str {
    let is_darwin = with_state(state, |s| s.platform.eq_ignore_ascii_case("darwin"));
    if is_darwin {
        "cmd+enter"
    } else {
        "ctrl+enter"
    }
}

fn save_timers(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>) {
    let snapshot: Vec<Timer> = with_state(state, |s| s.timers.values().cloned().collect());
    let serialized = serde_json::to_string(&snapshot).unwrap_or_else(|_| "[]".to_string());
    let res = api.set_setting(
        ctx,
        SetSettingOption::new(ACTIVE_TIMERS_KEY, serialized).is_local(true),
    );
    if !res.success && !res.err_msg.is_empty() {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Failed to save timers: {}", res.err_msg),
        );
    }
}

fn play_configured_sound(ctx: &Context, api: &WoxApi, selection: &str) {
    let Some(path) = sound_path_for_selection(selection) else {
        return;
    };
    let res = api.play_audio_effect(ctx, path);
    if !res.success && !res.err_msg.is_empty() {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Timer sound: {}", res.err_msg),
        );
    }
}

fn close_window(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>, timer_id: &str) {
    let entry = with_state(state, |s| s.windows.remove(timer_id));
    if let Some(win) = entry {
        let _ = api.window_close(ctx, &win.window_id, WindowCloseOption::default());
    }
}

fn update_window(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>, timer_id: &str) {
    let prep = with_state(state, |s| {
        let timer = s.timers.get(timer_id)?.clone();
        let entry = s.windows.get_mut(timer_id)?;
        entry.sequence += 1;
        Some((timer, entry.window_id.clone(), entry.sequence, entry.hovered))
    });
    let Some((timer, window_id, sequence, hovered)) = prep else {
        return;
    };

    let paused_label = if timer.paused {
        translation(ctx, api, "status_paused")
    } else {
        String::new()
    };
    let data = build_window_content(&timer, &paused_label, hovered, now_unix_ms());

    let still_current = with_state(state, |s| {
        s.windows
            .get(timer_id)
            .is_some_and(|w| w.window_id == window_id && w.sequence == sequence)
    });
    if !still_current {
        return;
    }

    let res = api.window_content_update(
        ctx,
        &window_id,
        WindowContentUpdateOption {
            data,
            sequence,
            ..Default::default()
        },
    );
    if !res.success && !res.err_msg.is_empty() {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Could not update timer window: {}", res.err_msg),
        );
    }
}

fn build_timer_result(
    ctx: &Context,
    api: &WoxApi,
    state: &Arc<Mutex<SharedState>>,
    timer: &Timer,
) -> QueryResult {
    let now = now_unix_ms();
    let rem = remaining_ms_at(timer, now);
    let is_pinned = with_state(state, |s| s.windows.contains_key(&timer.id));

    let mut subtitle_parts = Vec::new();
    let base_sub = if timer.note.is_empty() {
        timer.duration_label.clone()
    } else {
        timer.note.clone()
    };
    if !base_sub.is_empty() {
        subtitle_parts.push(base_sub);
    }
    if timer.paused {
        subtitle_parts.push(translation(ctx, api, "status_paused"));
    }
    let subtitle = subtitle_parts.join(" · ");

    let mut tails = vec![QueryResultTail::text(timer.duration_label.clone())];
    if is_pinned {
        tails.push(QueryResultTail::text(translation(ctx, api, "status_pinned")));
    }

    let mut context_data = ContextData::new();
    context_data.insert("timerId".to_string(), timer.id.clone());
    context_data.insert("durationMs".to_string(), timer.duration_ms.to_string());
    context_data.insert("durationLabel".to_string(), timer.duration_label.clone());
    context_data.insert("note".to_string(), timer.note.clone());

    let tid_pause = timer.id.clone();
    let state_pause = state.clone();
    let pause_action = api
        .action(
            ctx,
            i18n_key(if timer.paused {
                "action_resume"
            } else {
                "action_pause"
            }),
            move |c, a, _| {
                toggle_pause_timer(c, a, &state_pause, &tid_pause, None);
            },
        )
        .with_icon(WoxImage::svg(if timer.paused {
            action_icons::RESUME
        } else {
            action_icons::PAUSE
        }))
        .with_default(true)
        .with_prevent_hide(true)
        .with_context_data(context_data.clone());

    let tid_pin = timer.id.clone();
    let state_pin = state.clone();
    let pin_action = api
        .action(
            ctx,
            i18n_key(if is_pinned {
                "action_unpin_from_desktop"
            } else {
                "action_pin_on_desktop"
            }),
            move |c, a, _| {
                toggle_pin_timer(c, a, &state_pin, &tid_pin);
                update_row(c, a, &state_pin, &tid_pin, false);
            },
        )
        .with_icon(WoxImage::svg(if is_pinned {
            action_icons::UNPIN
        } else {
            action_icons::PIN
        }))
        .with_hotkey(primary_hotkey(state))
        .with_prevent_hide(true)
        .with_context_data(context_data.clone());

    let tid_edit = timer.id.clone();
    let state_edit = state.clone();
    let edit_note_action = api
        .form_action(ctx, i18n_key("action_edit_note"), move |c, a, form_ctx| {
            let note = form_ctx
                .values
                .get("note")
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let updated = with_state(&state_edit, |s| {
                if let Some(t) = s.timers.get_mut(&tid_edit) {
                    t.note = note;
                    true
                } else {
                    false
                }
            });
            if updated {
                save_timers(c, a, &state_edit);
                update_window(c, a, &state_edit, &tid_edit);
                a.refresh_query(c, RefreshQueryParam::default().preserve_selected_index(true));
            }
        })
        .with_icon(WoxImage::svg(action_icons::EDIT))
        .with_prevent_hide(true)
        .with_context_data(context_data.clone())
        .with_form(vec![json!({
            "Type": "textbox",
            "Value": {
                "Key": "note",
                "Label": i18n_key("edit_note_label"),
                "DefaultValue": timer.note,
                "Tooltip": i18n_key("edit_note_hint")
            },
            "DisabledInPlatforms": [],
            "IsPlatformSpecific": false
        })]);

    let tid_delete = timer.id.clone();
    let state_delete = state.clone();
    let delete_action = api
        .action(ctx, i18n_key("action_delete"), move |c, a, _| {
            delete_timer(c, a, &state_delete, &tid_delete);
        })
        .with_icon(WoxImage::svg(action_icons::DELETE))
        .with_prevent_hide(true)
        .with_context_data(context_data);

    let restore_data = ContextData::from([("timerId".to_string(), timer.id.clone())]);

    let score = 1_000_000 - (rem / 1000);
    QueryResult::new(format_remaining(rem))
        .with_id(timer.id.clone())
        .with_identity_key(format!("timer:{}", timer.id))
        .with_restore(
            QueryResultRestore::new()
                .with_data(restore_data)
                .with_dynamic(true),
        )
        .with_subtitle(subtitle)
        .with_icon(app_icon())
        .with_score(score)
        .with_tails(tails)
        .with_actions(vec![
            pause_action,
            pin_action,
            edit_note_action,
            delete_action,
        ])
}

fn build_start_result(
    ctx: &Context,
    api: &WoxApi,
    state: &Arc<Mutex<SharedState>>,
    duration_ms: i64,
    label: &str,
    note: &str,
) -> QueryResult {
    let mut context_data = ContextData::new();
    context_data.insert("durationMs".to_string(), duration_ms.to_string());
    context_data.insert("durationLabel".to_string(), label.to_string());
    context_data.insert("note".to_string(), note.to_string());

    let state_pinned = state.clone();
    let label_pinned = label.to_string();
    let note_pinned = note.to_string();
    let start_pinned = api
        .action(ctx, i18n_key("action_start_pinned"), move |c, a, _| {
            start_timer(c, a, &state_pinned, duration_ms, &label_pinned, &note_pinned, true);
        })
        .with_icon(WoxImage::svg(action_icons::PIN))
        .with_default(true)
        .with_context_data(context_data.clone());

    let state_bg = state.clone();
    let label_bg = label.to_string();
    let note_bg = note.to_string();
    let start_bg = api
        .action(ctx, i18n_key("action_start_background"), move |c, a, _| {
            start_timer(c, a, &state_bg, duration_ms, &label_bg, &note_bg, false);
        })
        .with_icon(WoxImage::svg(action_icons::START))
        .with_hotkey(primary_hotkey(state))
        .with_context_data(context_data);

    let title = format!("{} {}", translation(ctx, api, "start_title"), label);
    let subtitle = if note.is_empty() {
        i18n_key("start_subtitle")
    } else {
        note.to_string()
    };

    let mut restore_data = ContextData::new();
    restore_data.insert("durationMs".to_string(), duration_ms.to_string());
    restore_data.insert("durationLabel".to_string(), label.to_string());
    restore_data.insert("note".to_string(), note.to_string());

    QueryResult::new(title)
        .with_subtitle(subtitle)
        .with_icon(app_icon())
        .with_score(2_000_000)
        .with_identity_key(format!("timer:start:{duration_ms}:{note}"))
        .with_restore(QueryResultRestore::new().with_data(restore_data))
        .with_actions(vec![start_pinned, start_bg])
}

fn update_row(
    ctx: &Context,
    api: &WoxApi,
    state: &Arc<Mutex<SharedState>>,
    timer_id: &str,
    time_only: bool,
) {
    let maybe_timer = with_state(state, |s| {
        if !s.tracked.contains(timer_id) {
            return None;
        }
        s.timers.get(timer_id).cloned()
    });
    let Some(timer) = maybe_timer else {
        return;
    };

    if time_only {
        let title = format_remaining(remaining_ms_at(&timer, now_unix_ms()));
        api.update_result(ctx, UpdatableResult::new(timer_id).with_title(title));
        return;
    }

    let result = build_timer_result(ctx, api, state, &timer);
    api.update_result(
        ctx,
        UpdatableResult::new(timer_id)
            .with_title(result.title)
            .with_subtitle(result.sub_title)
            .with_icon(result.icon)
            .with_tails(result.tails)
            .with_actions(result.actions),
    );
}

fn ensure_ui_tick_alarm(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>) {
    let should_arm = with_state(state, |s| {
        let has_running = s.timers.values().any(|t| !t.paused);
        if has_running && !s.ui_tick_armed {
            s.ui_tick_armed = true;
            true
        } else {
            false
        }
    });
    if should_arm {
        let res = api.create_alarm(
            ctx,
            CreateAlarmOption::repeating(UI_TICK_ALARM_NAME, 1000)
                .with_delay_ms(1000)
                .persist_across_sessions(false),
        );
        if !res.success {
            with_state(state, |s| s.ui_tick_armed = false);
        }
    }
}

fn clear_ui_tick_alarm(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>) {
    let was_armed = with_state(state, |s| {
        let prev = s.ui_tick_armed;
        s.ui_tick_armed = false;
        prev
    });
    if was_armed {
        let _ = api.clear_alarm(ctx, ClearAlarmOption::new(UI_TICK_ALARM_NAME));
    }
}

fn schedule_timer_alarm(ctx: &Context, api: &WoxApi, timer: &Timer) {
    let res = api.create_alarm(
        ctx,
        CreateAlarmOption::at(alarm_name(&timer.id), timer.deadline_unix_ms),
    );
    if !res.success && !res.err_msg.is_empty() {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Failed to schedule alarm for {}: {}", timer.id, res.err_msg),
        );
    }
}

fn start_timer(
    ctx: &Context,
    api: &WoxApi,
    state: &Arc<Mutex<SharedState>>,
    duration_ms: i64,
    label: &str,
    note: &str,
    pinned: bool,
) -> Timer {
    let now = now_unix_ms();
    let timer = Timer {
        id: generate_id(),
        duration_label: label.to_string(),
        note: note.to_string(),
        duration_ms,
        deadline_unix_ms: now + duration_ms,
        remaining_ms: duration_ms,
        paused: false,
    };
    with_state(state, |s| {
        s.timers.insert(timer.id.clone(), timer.clone());
    });
    save_timers(ctx, api, state);
    schedule_timer_alarm(ctx, api, &timer);

    if pinned {
        toggle_pin_timer(ctx, api, state, &timer.id);
    } else {
        let display = if note.is_empty() { label } else { note };
        let msg = format!("{} {}", translation(ctx, api, "started"), display);
        api.show_toast_msg(ctx, ShowToastMsgOption::new(msg));
    }
    timer
}

fn toggle_pause_timer(
    ctx: &Context,
    api: &WoxApi,
    state: &Arc<Mutex<SharedState>>,
    timer_id: &str,
    expected_paused: Option<bool>,
) -> bool {
    let now = now_unix_ms();
    let updated = with_state(state, |s| {
        let t = s.timers.get_mut(timer_id)?;
        // A cached widget action must still describe the current timer state.
        if expected_paused
            .is_some_and(|paused| paused != t.paused || (!paused && t.deadline_unix_ms <= now))
        {
            return None;
        }
        if t.paused {
            t.deadline_unix_ms = now + t.remaining_ms;
            t.paused = false;
        } else {
            t.remaining_ms = remaining_ms_at(t, now);
            t.paused = true;
        }
        Some(t.clone())
    });
    let Some(timer) = updated else {
        return false;
    };

    save_timers(ctx, api, state);
    if timer.paused {
        let _ = api.clear_alarm(ctx, ClearAlarmOption::new(alarm_name(&timer.id)));
    } else {
        schedule_timer_alarm(ctx, api, &timer);
    }
    update_window(ctx, api, state, timer_id);
    update_row(ctx, api, state, timer_id, false);
    true
}

fn delete_timer(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>, timer_id: &str) {
    with_state(state, |s| {
        s.timers.remove(timer_id);
        s.tracked.remove(timer_id);
    });
    let _ = api.clear_alarm(ctx, ClearAlarmOption::new(alarm_name(timer_id)));
    close_window(ctx, api, state, timer_id);
    save_timers(ctx, api, state);
    api.refresh_query(ctx, RefreshQueryParam::default().preserve_selected_index(true));
}

fn toggle_pin_timer(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>, timer_id: &str) {
    let already_open = with_state(state, |s| s.windows.contains_key(timer_id));
    if already_open {
        close_window(ctx, api, state, timer_id);
        return;
    }

    let Some(timer) = with_state(state, |s| s.timers.get(timer_id).cloned()) else {
        return;
    };
    let paused_label = if timer.paused {
        translation(ctx, api, "status_paused")
    } else {
        String::new()
    };
    let rem_len = format_remaining(remaining_ms_at(&timer, now_unix_ms())).chars().count() as f64;
    let note_len = timer.note.chars().count() as f64;
    let width = (rem_len * 13.0 + 32.0).max(note_len * 11.0 + 24.0).clamp(128.0, 220.0);
    let content = build_window_content(&timer, &paused_label, false, now_unix_ms());

    let tid_ev = timer.id.clone();
    let state_ev = state.clone();
    let created = api.create_window(
        ctx,
        CreateWindowOption {
            content: WindowContent::wox_view(content),
            window: WindowOptions {
                width: Some(width),
                height: Some(76.0),
                movable: Some(true),
                closable: Some(true),
                hide_chrome: Some(true),
                drag_content: Some(true),
                topmost: Some(true),
                ..Default::default()
            },
        },
        move |event_ctx, event_api, event| match event.event_type {
            WindowEventType::Closed => {
                let removed = with_state(&state_ev, |s| {
                    if s.windows
                        .get(&tid_ev)
                        .is_some_and(|w| w.window_id == event.window_id)
                    {
                        s.windows.remove(&tid_ev);
                        true
                    } else {
                        false
                    }
                });
                if removed {
                    update_row(event_ctx, event_api, &state_ev, &tid_ev, false);
                }
            }
            WindowEventType::WoxViewEvent => {
                let matches_window = with_state(&state_ev, |s| {
                    s.windows
                        .get(&tid_ev)
                        .is_some_and(|w| w.window_id == event.window_id)
                });
                if !matches_window {
                    return;
                }
                let handler = event
                    .data
                    .get("Handler")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if handler == "close" {
                    close_window(event_ctx, event_api, &state_ev, &tid_ev);
                    update_row(event_ctx, event_api, &state_ev, &tid_ev, false);
                } else if handler == "hover" {
                    if let Some(inside) = event
                        .data
                        .get("Args")
                        .and_then(|v| v.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|v| v.as_bool())
                    {
                        let changed = with_state(&state_ev, |s| {
                            if let Some(entry) = s.windows.get_mut(&tid_ev) {
                                if entry.hovered != inside {
                                    entry.hovered = inside;
                                    return true;
                                }
                            }
                            false
                        });
                        if changed {
                            update_window(event_ctx, event_api, &state_ev, &tid_ev);
                        }
                    }
                }
            }
            WindowEventType::Error => {
                if !event.err_msg.is_empty() {
                    event_api.log(
                        event_ctx,
                        LogLevel::Error,
                        format!("Timer window: {}", event.err_msg),
                    );
                }
            }
            _ => {}
        },
    );

    if !created.success || created.window_id.is_empty() {
        api.log(
            ctx,
            LogLevel::Error,
            format!("Could not create timer window: {}", created.err_msg),
        );
        return;
    }

    let timer_still_exists = with_state(state, |s| s.timers.contains_key(timer_id));
    if !timer_still_exists {
        let _ = api.window_close(ctx, &created.window_id, WindowCloseOption::default());
        return;
    }

    with_state(state, |s| {
        s.windows.insert(
            timer_id.to_string(),
            PinnedWindow {
                window_id: created.window_id.clone(),
                sequence: 0,
                hovered: false,
            },
        );
    });

    update_window(ctx, api, state, timer_id);
    let shown = api.window_show(ctx, &created.window_id, WindowShowOption { activate: false });
    if !shown.success {
        close_window(ctx, api, state, timer_id);
    }
}

fn finish_timer(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>, timer_id: &str) {
    let removed = with_state(state, |s| {
        let t = s.timers.remove(timer_id)?;
        let was_tracked = s.tracked.remove(timer_id);
        Some((t, was_tracked))
    });
    let Some((timer, was_tracked)) = removed else {
        return;
    };

    let _ = api.clear_alarm(ctx, ClearAlarmOption::new(alarm_name(timer_id)));
    close_window(ctx, api, state, timer_id);
    save_timers(ctx, api, state);

    let selection = api.get_setting(ctx, COMPLETION_SOUND_KEY);
    play_configured_sound(ctx, api, &selection);

    let display = if timer.note.is_empty() {
        timer.duration_label.as_str()
    } else {
        timer.note.as_str()
    };
    let msg = format!("{} {}", translation(ctx, api, "finished"), display);
    api.show_toast_msg(ctx, ShowToastMsgOption::new(msg));

    if was_tracked {
        api.refresh_query(ctx, RefreshQueryParam::default().preserve_selected_index(true));
    }
}

fn sweep_expired_timers(ctx: &Context, api: &WoxApi, state: &Arc<Mutex<SharedState>>) {
    let now = now_unix_ms();
    let expired_ids: Vec<String> = with_state(state, |s| {
        s.timers
            .values()
            .filter(|t| !t.paused && remaining_ms_at(t, now) <= 0)
            .map(|t| t.id.clone())
            .collect()
    });
    for id in expired_ids {
        finish_timer(ctx, api, state, &id);
    }
}

impl WoxPlugin for TimerPlugin {
    fn get_widget_snapshots(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: wox_plugin::GetWidgetSnapshotsOption,
    ) -> PluginResult<wox_plugin::GetWidgetSnapshotsResult> {
        widget::snapshots(self, ctx, api, option)
    }

    fn run_widget_action(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: wox_plugin::RunWidgetActionOption,
    ) -> PluginResult<wox_plugin::RunWidgetActionResult> {
        widget::widget_action(self, ctx, api, option)
    }

    fn init(&mut self, ctx: &Context, api: &WoxApi, params: InitParams) -> PluginResult<()> {
        with_state(&self.state, |s| {
            s.platform = params.platform;
            s.timers.clear();
            s.windows.clear();
            s.tracked.clear();
            s.ui_tick_armed = false;
        });

        api.on_setting_changed(ctx, |c, a, key, value| {
            if key == COMPLETION_SOUND_KEY {
                play_configured_sound(c, a, &value);
            }
        });

        let raw = api.get_setting(ctx, ACTIVE_TIMERS_KEY);
        if !raw.is_empty() {
            match serde_json::from_str::<Vec<Timer>>(&raw) {
                Ok(stored) => {
                    with_state(&self.state, |s| {
                        for t in stored {
                            if !t.id.is_empty() && t.duration_ms > 0 {
                                s.timers.insert(t.id.clone(), t);
                            }
                        }
                    });
                }
                Err(err) => {
                    api.log(
                        ctx,
                        LogLevel::Error,
                        format!("Failed to load timers: {err}"),
                    );
                }
            }
        }

        // Ensure future running timers restored from settings have persistent alarms scheduled.
        let now = now_unix_ms();
        let existing_alarms: HashSet<String> = api
            .list_alarms(ctx)
            .alarms
            .into_iter()
            .map(|a| a.name)
            .collect();
        let running_future: Vec<Timer> = with_state(&self.state, |s| {
            s.timers
                .values()
                .filter(|t| !t.paused && t.deadline_unix_ms > now)
                .cloned()
                .collect()
        });
        for t in running_future {
            if !existing_alarms.contains(&alarm_name(&t.id)) {
                schedule_timer_alarm(ctx, api, &t);
            }
        }

        let state_enter = self.state.clone();
        api.on_enter_plugin_query(ctx, move |c, a| {
            ensure_ui_tick_alarm(c, a, &state_enter);
        });

        let state_leave = self.state.clone();
        api.on_leave_plugin_query(ctx, move |c, a| {
            clear_ui_tick_alarm(c, a, &state_leave);
        });

        let state_unload = self.state.clone();
        api.on_unload(ctx, move |c, a| {
            clear_ui_tick_alarm(c, a, &state_unload);
            let ids: Vec<String> = with_state(&state_unload, |s| s.windows.keys().cloned().collect());
            for id in ids {
                close_window(c, a, &state_unload, &id);
            }
        });

        Ok(())
    }

    fn query(&mut self, ctx: &Context, api: &WoxApi, query: Query) -> PluginResult<QueryResponse> {
        sweep_expired_timers(ctx, api, &self.state);

        let mut results = Vec::new();
        if let Some((duration_ms, label, note)) = parse_duration(&query.search) {
            results.push(build_start_result(
                ctx,
                api,
                &self.state,
                duration_ms,
                &label,
                &note,
            ));
        }

        let now = now_unix_ms();
        let mut sorted_timers: Vec<Timer> = with_state(&self.state, |s| {
            s.tracked.clear();
            s.timers.values().cloned().collect()
        });
        sorted_timers.sort_by_key(|t| remaining_ms_at(t, now));

        let has_running = sorted_timers.iter().any(|t| !t.paused);
        for t in &sorted_timers {
            with_state(&self.state, |s| {
                s.tracked.insert(t.id.clone());
            });
            results.push(build_timer_result(ctx, api, &self.state, t));
        }

        if has_running {
            ensure_ui_tick_alarm(ctx, api, &self.state);
        } else {
            clear_ui_tick_alarm(ctx, api, &self.state);
        }

        if results.is_empty() {
            results.push(
                QueryResult::new(i18n_key("no_timers"))
                    .with_subtitle(i18n_key("no_timers_subtitle"))
                    .with_icon(app_icon())
                    .with_score(1),
            );
        }

        Ok(QueryResponse::from_results(results))
    }

    fn restore_query_result(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        request: RestoreQueryResultRequest,
    ) -> PluginResult<Option<QueryResult>> {
        if let Some(tid) = request
            .data
            .get("timerId")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                request
                    .identity_key
                    .strip_prefix("timer:")
                    .filter(|rest| !rest.starts_with("start:") && !rest.is_empty())
            })
        {
            sweep_expired_timers(ctx, api, &self.state);
            let maybe_timer = with_state(&self.state, |s| {
                let t = s.timers.get(tid).cloned()?;
                s.tracked.insert(t.id.clone());
                Some(t)
            });
            return Ok(maybe_timer.map(|timer| build_timer_result(ctx, api, &self.state, &timer)));
        }

        let Some(duration_ms) = request
            .data
            .get("durationMs")
            .and_then(|v| v.parse::<i64>().ok())
        else {
            return Ok(None);
        };
        if duration_ms <= 0 || duration_ms > MAX_DURATION_MS {
            return Ok(None);
        }
        let label = request
            .data
            .get("durationLabel")
            .cloned()
            .unwrap_or_default();
        let note = request.data.get("note").cloned().unwrap_or_default();
        Ok(Some(build_start_result(
            ctx,
            api,
            &self.state,
            duration_ms,
            &label,
            &note,
        )))
    }

    fn on_alarm(&mut self, ctx: &Context, api: &WoxApi, alarm: PluginAlarm) -> PluginResult<()> {
        if alarm.name == UI_TICK_ALARM_NAME {
            if !api.is_visible(ctx) {
                clear_ui_tick_alarm(ctx, api, &self.state);
                return Ok(());
            }
            sweep_expired_timers(ctx, api, &self.state);
            let tracked_running: Vec<String> = with_state(&self.state, |s| {
                let any_running = s.timers.values().any(|t| !t.paused);
                if !any_running || s.tracked.is_empty() {
                    return Vec::new();
                }
                s.tracked
                    .iter()
                    .filter(|id| s.timers.get(*id).is_some_and(|t| !t.paused))
                    .cloned()
                    .collect()
            });
            if tracked_running.is_empty() {
                clear_ui_tick_alarm(ctx, api, &self.state);
                return Ok(());
            }
            for id in tracked_running {
                update_row(ctx, api, &self.state, &id, true);
            }
            return Ok(());
        }

        if let Some(timer_id) = alarm.name.strip_prefix("timer:") {
            finish_timer(ctx, api, &self.state, timer_id);
        }
        Ok(())
    }

    fn on_manifest_tool(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        handler: &str,
        option: InvokePluginToolHandlerOption,
    ) -> InvokePluginToolHandlerResult {
        if handler != "tool_start_timer" {
            return InvokePluginToolHandlerResult::err(
                "TOOL_NOT_FOUND",
                format!("unhandled manifest tool handler: {handler}"),
            );
        }
        let Some(seconds) = option
            .arguments
            .get("duration_seconds")
            .and_then(|v| v.as_i64())
        else {
            return InvokePluginToolHandlerResult::err(
                "INVALID_ARGUMENT",
                "duration_seconds is required",
            );
        };
        if !(1..=315_360_000).contains(&seconds) {
            return InvokePluginToolHandlerResult::err(
                "INVALID_ARGUMENT",
                "duration_seconds must be between 1 and 315360000",
            );
        }
        let note = option
            .arguments
            .get("note")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let label = format!("{seconds}s");
        let now = now_unix_ms();
        let timer = Timer {
            id: generate_id(),
            duration_label: label,
            note,
            duration_ms: seconds * 1000,
            deadline_unix_ms: now + seconds * 1000,
            remaining_ms: seconds * 1000,
            paused: false,
        };
        with_state(&self.state, |s| {
            s.timers.insert(timer.id.clone(), timer.clone());
        });
        save_timers(ctx, api, &self.state);
        schedule_timer_alarm(ctx, api, &timer);

        let mut out = Map::new();
        out.insert("timer_id".to_string(), Value::String(timer.id));
        InvokePluginToolHandlerResult::ok(out)
    }
}

export_wox_plugin!(TimerPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_notes() {
        assert_eq!(
            parse_duration("1h15m tea"),
            Some((4_500_000, "1h 15m".to_string(), "tea".to_string()))
        );
        assert_eq!(
            parse_duration("1m备注").map(|(_, _, n)| n),
            Some("备注".to_string())
        );
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("999999999999999999h"), None);
        assert_eq!(format_remaining(3_723_000), "1h 02m 03s");
        assert_eq!(format_remaining(300_000), "05:00");
    }

    #[test]
    fn maps_sound_selections() {
        assert_eq!(sound_path_for_selection("chime"), Some("sounds/chime.wav"));
        assert_eq!(
            sound_path_for_selection("double-tap"),
            Some("sounds/double-tap.wav")
        );
        assert_eq!(sound_path_for_selection("rising"), Some("sounds/rising.wav"));
        assert_eq!(sound_path_for_selection("off"), None);
        assert_eq!(sound_path_for_selection("unknown"), None);
    }

    #[test]
    fn builds_woxview_timer_window_tree() {
        let timer = Timer {
            id: "t1".to_string(),
            duration_label: "5m".to_string(),
            note: "tea".to_string(),
            duration_ms: 300_000,
            deadline_unix_ms: 1_700_000_300_000,
            remaining_ms: 300_000,
            paused: false,
        };
        let tree: Value = serde_json::from_str(&build_window_content(
            &timer,
            "Paused",
            false,
            1_700_000_000_000,
        ))
        .unwrap();
        assert_eq!(tree["version"], 1);
        assert_eq!(tree["root"]["props"]["style"]["backgroundColor"], "$background");
        assert_eq!(tree["root"]["props"]["onHoverChange"]["$handler"], "hover");
        let timer_node = &tree["root"]["children"][0]["children"][0];
        assert_eq!(timer_node["type"], "timer");
        assert_eq!(timer_node["props"]["direction"], "down");
        assert_eq!(timer_node["props"]["duration"], 300_000);
        assert_eq!(timer_node["props"]["elapsed"], 0);
        assert_eq!(timer_node["props"]["format"], "MM:SS");
        assert_eq!(timer_node["props"]["running"], true);
        assert_eq!(timer_node["props"]["paused"], false);
        assert_eq!(
            timer_node["props"]["playbackId"],
            "t1-1700000300000"
        );
        assert_eq!(tree["root"]["children"].as_array().unwrap().len(), 1);

        let hovered_tree: Value = serde_json::from_str(&build_window_content(
            &Timer {
                paused: true,
                remaining_ms: 3_723_000,
                duration_ms: 4_000_000,
                ..timer
            },
            "Paused",
            true,
            1_700_000_000_000,
        ))
        .unwrap();
        assert_eq!(
            hovered_tree["root"]["children"][0]["children"][0]["props"]["format"],
            "HH:MM:SS"
        );
        assert_eq!(
            hovered_tree["root"]["children"][0]["children"][1]["props"]["text"],
            "tea · Paused"
        );
        assert_eq!(
            hovered_tree["root"]["children"][1]["props"]["onPress"]["$handler"],
            "close"
        );
    }
}
