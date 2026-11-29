import { execFile } from "node:child_process"
import { join } from "node:path"
import { promisify } from "node:util"

const run = promisify(execFile)
const options = { timeout: 5000, windowsHide: true }

export async function playCompletionSound(pluginDirectory: string, selection: string): Promise<void> {
  if (!["chime", "double-tap", "rising"].includes(selection)) return
  const file = join(pluginDirectory, "sounds", selection + ".wav")

  if (process.platform === "darwin") {
    await run("/usr/bin/afplay", [file], options)
  } else if (process.platform === "win32") {
    const script = "$ErrorActionPreference = 'Stop'; (New-Object System.Media.SoundPlayer($env:WOX_TIMER_SOUND)).PlaySync()"
    await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
      ...options,
      env: { ...process.env, WOX_TIMER_SOUND: file }
    })
  } else if (process.platform === "linux") {
    // Linux desktops may provide PipeWire, PulseAudio or only ALSA utilities.
    for (const player of ["pw-play", "paplay", "aplay"]) {
      try {
        await run(player, [file], options)
        return
      } catch (error) {
        if (player === "aplay") throw error
      }
    }
  }
}
