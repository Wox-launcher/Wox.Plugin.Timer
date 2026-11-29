import { randomUUID } from "node:crypto"
import { playCompletionSound } from "./sound"
import { Context, Plugin, PluginWindow, PublicAPI, Query, QueryResponse, Result, WoxViewNode, WoxViewTree } from "@wox-launcher/wox-plugin"

type Timer = { id: string; durationLabel: string; note: string; durationMs: number; deadlineUnixMs: number; remainingMs: number; paused: boolean }
let api: PublicAPI
let pluginDirectory: string
let timers = new Map<string, Timer>()
let windows = new Map<string, { window: PluginWindow; sequence: number; hovered: boolean }>()
let tracked = new Set<string>()
let interval: ReturnType<typeof setInterval>
let ticking = false
let saveQueue = Promise.resolve()
const icon = { ImageType: "relative" as const, ImageData: "images/app.svg" }
const key = (s: string) => `i18n:plugin_timer_${s}`
const hotkey = process.platform === "darwin" ? "cmd+enter" : "ctrl+enter"

export function parseDuration(input: string): { durationMs: number; label: string; note: string } | null {
  let rest = input.trim(),
    durationMs = 0
  const parts: string[] = []
  while (true) {
    const match = /^\s*(\d+)\s*([hms])/i.exec(rest)
    if (!match) break
    const value = Number(match[1]),
      unit = match[2].toLowerCase()
    durationMs += value * ({ h: 3600000, m: 60000, s: 1000 }[unit] || 0)
    parts.push(`${value}${unit}`)
    rest = rest.slice(match[0].length)
  }
  if (!Number.isSafeInteger(durationMs) || durationMs <= 0 || durationMs > 315360000000) return null
  return { durationMs, label: parts.join(" "), note: rest.trim() }
}
export function formatRemaining(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000)),
    h = Math.floor(total / 3600),
    m = Math.floor((total % 3600) / 60),
    s = total % 60
  return h ? `${h}h ${String(m).padStart(2, "0")}m ${String(s).padStart(2, "0")}s` : `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`
}
const remaining = (t: Timer) => Math.max(0, t.paused ? t.remainingMs : t.deadlineUnixMs - Date.now())
const translation = (ctx: Context, name: string) => api.GetTranslation(ctx, `plugin_timer_${name}`)

// Serialize snapshots so a slower earlier write cannot replace a newer timer state.
function save(ctx: Context): Promise<void> {
  const value = JSON.stringify([...timers.values()])
  saveQueue = saveQueue
    .catch(() => {})
    .then(async () => {
      const result = await api.SetSetting(ctx, { Key: "activeTimers", Value: value, IsLocal: true })
      if (!result.Success) throw new Error(result.ErrMsg)
    })
  return saveQueue
}
async function closeWindow(ctx: Context, id: string): Promise<void> {
  const entry = windows.get(id)
  windows.delete(id)
  if (entry) await entry.window.Close(ctx, {})
}
async function windowContent(ctx: Context, t: Timer, hovered = false): Promise<string> {
  const paused = t.paused ? await translation(ctx, "status_paused") : ""
  const note = [t.note, t.paused ? paused : ""].filter(Boolean).join(" · ")
  const tree: WoxViewTree = {
    version: 1,
    root: {
      type: "stack",
      props: { onHoverChange: { $handler: "hover" }, style: { height: 76, backgroundColor: "$background" } },
      children: [
        {
          type: "column",
          props: { style: { left: 0, right: 0, top: 0, bottom: 0, padding: 8, gap: 5, alignItems: "center", justifyContent: "center" } },
          children: [
            { type: "text", key: "time", props: { text: formatRemaining(remaining(t)), style: { fontSize: 22, fontWeight: "semibold", color: "$text", maxLines: 1, textAlign: "center" } } },
            ...(note ? [{ type: "text", key: "note", props: { text: note, style: { fontSize: 11, color: "$textSecondary", maxLines: 1, textAlign: "center" } } } satisfies WoxViewNode] : [])
          ]
        },
        ...(hovered ? [{ type: "icon-button", key: "close", props: { icon: "control.close", iconColorMode: "tint", label: key("action_unpin_from_desktop"), onPress: { $handler: "close" }, style: { right: 4, top: 4, width: 24, height: 24 } } } satisfies WoxViewNode] : [])
      ]
    }
  }
  return JSON.stringify(tree)
}
async function updateWindow(ctx: Context, t: Timer): Promise<void> {
  const entry = windows.get(t.id)
  if (!entry) return
  const sequence = ++entry.sequence
  const data = await windowContent(ctx, t, entry.hovered)
  if (windows.get(t.id) !== entry || sequence !== entry.sequence) return
  const result = await entry.window.Content.Update(ctx, { Data: data, Sequence: sequence })
  if (!result.Success && windows.get(t.id) === entry && sequence === entry.sequence) throw new Error(result.ErrMsg || "Could not update timer window")
}
async function pin(ctx: Context, t: Timer): Promise<void> {
  if (windows.has(t.id)) {
    await closeWindow(ctx, t.id)
    return
  }
  const created = await api.CreateWindow(ctx, {
    Window: {
      Width: Math.min(220, Math.max(128, formatRemaining(remaining(t)).length * 13 + 32, Array.from(t.note).length * 11 + 24)),
      Height: 76,
      Movable: true,
      Closable: true,
      HideChrome: true,
      DragContent: true,
      Topmost: true
    },
    Content: { Type: "woxview", Data: await windowContent(ctx, t) },
    OnEvent: async (eventCtx, event) => {
      if (event.Type === "closed" && windows.get(t.id)?.window.ID === event.WindowID) {
        windows.delete(t.id)
        await updateRow(eventCtx, t.id)
      }
      if (event.Type === "woxview_event" && typeof event.Data === "object" && event.Data !== null && "Handler" in event.Data && event.Data.Handler === "close" && windows.get(t.id)?.window.ID === event.WindowID) {
        await closeWindow(eventCtx, t.id)
        await updateRow(eventCtx, t.id)
      }
      if (event.Type === "woxview_event" && typeof event.Data === "object" && event.Data !== null && "Handler" in event.Data && event.Data.Handler === "hover" && "Args" in event.Data && Array.isArray(event.Data.Args) && typeof event.Data.Args[0] === "boolean") {
        const entry = windows.get(t.id)
        if (entry && entry.window.ID === event.WindowID && entry.hovered !== event.Data.Args[0]) {
          entry.hovered = event.Data.Args[0]
          await updateWindow(eventCtx, t)
        }
      }
      if (event.Type === "error") await api.Log(eventCtx, "Error", `Timer window: ${event.ErrMsg}`)
    }
  })
  if (!created.Success || !created.Window) throw new Error(created.ErrMsg || "Could not create timer window")
  if (!timers.has(t.id)) {
    await created.Window.Close(ctx, {})
    return
  }
  windows.set(t.id, { window: created.Window, sequence: 0, hovered: false })
  try {
    await updateWindow(ctx, t)
    const shown = await created.Window.Show(ctx, {})
    if (!shown.Success) throw new Error(shown.ErrMsg)
  } catch (error) {
    await closeWindow(ctx, t.id)
    throw error
  }
}
async function start(ctx: Context, durationMs: number, label: string, note: string, pinned: boolean): Promise<Timer> {
  const t: Timer = { id: randomUUID(), durationLabel: label, note, durationMs, deadlineUnixMs: Date.now() + durationMs, remainingMs: durationMs, paused: false }
  timers.set(t.id, t)
  await save(ctx)
  if (pinned) {
    await pin(ctx, t)
  } else {
    await api.ShowToastMsg(ctx, { Message: `${await translation(ctx, "started")} ${note || label}` })
  }
  return t
}
async function startResult(ctx: Context, durationMs: number, label: string, note: string): Promise<Result> {
  const data = { durationMs: String(durationMs), durationLabel: label, note }
  return {
    Title: `${await translation(ctx, "start_title")} ${label}`,
    SubTitle: note || key("start_subtitle"),
    Icon: icon,
    Score: 2000000,
    IdentityKey: `timer:start:${durationMs}:${note}`,
    Actions: [
      {
        Name: key("action_start_pinned"),
        IsDefault: true,
        ContextData: data,
        Action: async c => {
          await start(c, durationMs, label, note, true)
        }
      },
      {
        Name: key("action_start_background"),
        Hotkey: hotkey,
        ContextData: data,
        Action: async c => {
          await start(c, durationMs, label, note, false)
        }
      }
    ]
  }
}
async function timerResult(ctx: Context, t: Timer): Promise<Result> {
  const data = { timerId: t.id, durationMs: String(t.durationMs), durationLabel: t.durationLabel, note: t.note }
  const subtitle = [t.note || t.durationLabel, t.paused ? await translation(ctx, "status_paused") : ""].filter(Boolean).join(" · ")
  return {
    Id: t.id,
    IdentityKey: `timer:${t.id}`,
    Title: formatRemaining(remaining(t)),
    SubTitle: subtitle,
    Icon: icon,
    Score: 1000000 - Math.floor(remaining(t) / 1000),
    Tails: [{ Type: "text", Text: t.durationLabel }, ...(windows.has(t.id) ? [{ Type: "text" as const, Text: await translation(ctx, "status_pinned") }] : [])],
    Actions: [
      {
        Name: key(t.paused ? "action_resume" : "action_pause"),
        IsDefault: true,
        PreventHideAfterAction: true,
        ContextData: data,
        Action: async c => {
          if (t.paused) {
            t.deadlineUnixMs = Date.now() + t.remainingMs
            t.paused = false
          } else {
            t.remainingMs = remaining(t)
            t.paused = true
          }
          await save(c)
          await updateWindow(c, t)
          await updateRow(c, t.id)
        }
      },
      {
        Name: key(windows.has(t.id) ? "action_unpin_from_desktop" : "action_pin_on_desktop"),
        Hotkey: hotkey,
        PreventHideAfterAction: true,
        ContextData: data,
        Action: async c => {
          await pin(c, t)
          await updateRow(c, t.id)
        }
      },
      {
        Type: "form",
        Name: key("action_edit_note"),
        PreventHideAfterAction: true,
        ContextData: data,
        Form: [{ Type: "textbox", Value: { Key: "note", Label: key("edit_note_label"), DefaultValue: t.note, Tooltip: key("edit_note_hint") }, DisabledInPlatforms: [], IsPlatformSpecific: false }],
        OnSubmit: async (c, action) => {
          t.note = (action.Values.note || "").trim()
          await save(c)
          await updateWindow(c, t)
          await api.RefreshQuery(c, { PreserveSelectedIndex: true })
        }
      },
      {
        Name: key("action_delete"),
        PreventHideAfterAction: true,
        ContextData: data,
        Action: async c => {
          timers.delete(t.id)
          await closeWindow(c, t.id)
          await save(c)
          await api.RefreshQuery(c, { PreserveSelectedIndex: true })
        }
      }
    ]
  }
}
async function updateRow(ctx: Context, id: string, timeOnly = false): Promise<void> {
  const t = timers.get(id)
  if (!t || !tracked.has(id)) return
  if (timeOnly) {
    await api.UpdateResult(ctx, { Id: id, Title: formatRemaining(remaining(t)) })
    return
  }
  const result = await timerResult(ctx, t)
  await api.UpdateResult(ctx, { Id: id, Title: result.Title, SubTitle: result.SubTitle, Icon: result.Icon, Tails: result.Tails, Actions: result.Actions })
}
async function tick(ctx: Context): Promise<void> {
  for (const t of [...timers.values()]) {
    if (!t.paused && remaining(t) <= 0) {
      timers.delete(t.id)
      await closeWindow(ctx, t.id)
      await save(ctx)
      void api.GetSetting(ctx, "completionSound")
        .then(selection => playCompletionSound(pluginDirectory, selection))
        .catch(error => api.Log(ctx, "Error", `Timer sound: ${String(error)}`))
      await api.ShowToastMsg(ctx, { Message: `${await translation(ctx, "finished")} ${t.note || t.durationLabel}` })
      if (tracked.delete(t.id)) await api.RefreshQuery(ctx, { PreserveSelectedIndex: true })
    } else {
      await updateWindow(ctx, t)
      await updateRow(ctx, t.id, true)
    }
  }
}
export const plugin: Plugin = {
  init: async (ctx, params) => {
    api = params.API
    pluginDirectory = params.PluginDirectory
    await api.OnSettingChanged(ctx, (c, key, value) => {
      if (key === "completionSound") {
        void playCompletionSound(pluginDirectory, value).catch(error => api.Log(c, "Error", `Timer sound preview: ${String(error)}`))
      }
    })
    timers = new Map()
    windows = new Map()
    tracked = new Set()
    const raw = await api.GetSetting(ctx, "activeTimers")
    if (raw) {
      try {
        const stored: Timer[] = JSON.parse(raw)
        for (const t of stored) if (t.id && t.durationMs > 0) timers.set(t.id, t)
      } catch (error) {
        await api.Log(ctx, "Error", `Failed to load timers: ${String(error)}`)
      }
    }
    await api.OnMRURestore(ctx, async (c, mru) => {
      const data = mru.ContextData,
        t = timers.get(data.timerId)
      if (t) {
        tracked.add(t.id)
        return timerResult(c, t)
      }
      const duration = Number(data.durationMs)
      return Number.isSafeInteger(duration) && duration > 0 ? startResult(c, duration, data.durationLabel, data.note || "") : null
    })
    await api.RegisterPluginTool(ctx, {
      Tool: {
        Name: "start_timer",
        Description: "Start a countdown timer in the background",
        InputSchema: {
          type: "object",
          properties: { duration_seconds: { type: "integer", minimum: 1, maximum: 315360000 }, note: { type: "string" } },
          required: ["duration_seconds"],
          additionalProperties: false
        },
        OutputSchema: { type: "object", properties: { timer_id: { type: "string" } }, required: ["timer_id"] },
        Annotations: { ReadOnly: false, Destructive: false, Idempotent: false, RequiresUI: false }
      },
      Handler: async (c, option) => {
        const seconds = Number(option.Arguments.duration_seconds),
          note = String(option.Arguments.note || "")
        const t: Timer = { id: randomUUID(), durationLabel: `${seconds}s`, note, durationMs: seconds * 1000, deadlineUnixMs: Date.now() + seconds * 1000, remainingMs: seconds * 1000, paused: false }
        timers.set(t.id, t)
        await save(c)
        return { Output: { timer_id: t.id } }
      }
    })
    await tick(ctx)
    interval = setInterval(() => {
      if (ticking) return
      ticking = true
      void tick(ctx)
        .catch(error => api.Log(ctx, "Error", `Timer tick: ${String(error)}`))
        .finally(() => {
          ticking = false
        })
    }, 1000)
    await api.OnUnload(ctx, async c => {
      clearInterval(interval)
      for (const id of windows.keys()) await closeWindow(c, id)
    })
  },
  query: async (ctx: Context, query: Query): Promise<QueryResponse> => {
    tracked = new Set()
    const results: Result[] = [],
      parsed = parseDuration(query.Search)
    if (parsed) results.push(await startResult(ctx, parsed.durationMs, parsed.label, parsed.note))
    for (const t of [...timers.values()].sort((a, b) => remaining(a) - remaining(b))) {
      tracked.add(t.id)
      results.push(await timerResult(ctx, t))
    }
    if (!results.length) results.push({ Title: key("no_timers"), SubTitle: key("no_timers_subtitle"), Icon: icon, Score: 1 })
    return { Results: results }
  }
}
