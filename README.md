# Timer

Create countdowns with `timer 5m`, `timer 1h 15m`, or `timer 1m tea`.

Completion notifications are silent by default. In the Timer plugin settings, choose **Chime**, **Double tap**, or **Rising notes** to hear a preview and use that sound when a countdown finishes. Choose **None** to turn the sound off. On Linux, playback uses an installed `pw-play`, `paplay`, or `aplay` utility.

![](./screenshot.png)

![](./countdown.png)

# Install

`wpm install timer`

## Homepage widget

**Next timer** shows the next running countdown, or a paused timer when none are running. Use its action to pause or resume it. Find it in Wox Settings under **UI → Widgets → Manage widgets**.

Building this version requires a sibling Wox checkout with the homepage widget SDK in `../Wox/wox.plugin.rust`.
