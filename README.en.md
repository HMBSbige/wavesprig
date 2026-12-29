<div align="center">

<img src="assets/icon.svg" width="96" alt="">

# WaveSprig

**Hear what you love. Record what's real.**

[简体中文](README.md) · English

![Windows 11 x64](https://img.shields.io/badge/Windows%2011-x64-0078D4) [![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3DA639)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/monitor-en-dark.png">
  <img src="docs/images/monitor-en-light.png" width="820" alt="WaveSprig monitoring headphones: the game and Discord are captured, while music and the browser are excluded">
</picture>

</div>

WaveSprig captures audio before device effects such as virtual surround and EQ. Send apps to separate OBS tracks or record directly to WAV.

```mermaid
flowchart LR
    A["Game · Voice chat · Music"] --> W(["WaveSprig"])
    W --> E["Device effects<br>Virtual surround · EQ"] --> H["What you hear"]
    W -. a copy .-> R["OBS tracks · WAV recordings"]
```

## Highlights

- **Uninterrupted playback.** Your effects stay active with no extra buffering. Playback continues even if OBS or WaveSprig freezes or exits.
- **Separate tracks by app.** Each OBS source has its own app filters and mix.
- **Recording-only processing.** Downmixing surround sound to stereo, adjusting gain and applying a limiter affect only the recording.
- **Reversible setup.** Disabling or uninstalling WaveSprig restores the original effects while preserving later changes you or your drivers made to the effects chain.

## Requirements

- Windows 11 (x64)
- OBS Studio 33.0.0 or later (optional)

> [!IMPORTANT]
> WaveSprig isn't signed by Microsoft, so Windows audio protection has to be turned off for it to work. While it's off, other unsigned audio components can load too, and some copy-protected content may not play. You can turn it back on after uninstalling WaveSprig.

## Getting started

1. Open `wavesprig.exe` and turn off audio protection under **Diagnostics**.
2. Select the playback device you want to record, choose **Enable**, then restart the Windows Audio service when prompted. All sound cuts out for a few seconds.

**Using OBS**

1. Install the plugin under **OBS integration**, then restart OBS.
2. Add a **WaveSprig Tap Audio** source and select the same playback device.

> [!TIP]
> If OBS is also capturing Desktop Audio from the same device, mute or remove it, or you'll record everything twice.

**Local recording**

Click **Mix WAV** to choose a format and folder, then **Start recording**. You can save the mix and a raw WAV for each stream at the same time.

## Recording apps separately

Add one WaveSprig source per group of apps in OBS. Include or exclude apps in each source’s properties, then assign tracks in **Advanced Audio Properties**. You can close WaveSprig after setup.

<div align="center">
<img src="docs/images/obs-en.png" width="600" alt="Capture scope in the OBS source properties, set to capture only Discord.exe">
</div>

| OBS capture scope | What's recorded |
| --- | --- |
| All sound (default) | All audio passing through WaveSprig on the device, even if the app is unknown |
| Only listed apps | Audio from apps on the list |
| All except listed apps | Audio from apps outside the list |
| Selected streams | Only the streams you select. Reselect them when an app reopens them. |

Windows doesn't identify the app behind each stream at the point where WaveSprig captures audio. When you filter by app, WaveSprig uses these identification results:

- **Confirmed**: WaveSprig checks the identified app against your list.
- **Guess**: WaveSprig matches changes in audio levels to an app. It uses that match only if you enable **Use guesses**. An incorrect match can let unwanted audio through or exclude audio you want.
- **Unknown or guesses disabled**: All possible sources must match your rules. You can listen to the stream in WaveSprig and confirm its source manually.

The menu next to **Local capture** affects local recordings only, not OBS.

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/scope-en-dark.png">
  <img src="docs/images/scope-en-light.png" width="720" alt="WaveSprig capture scope set to Only these apps, with Discord.exe and Game.exe selected">
</picture>
</div>

Open OBS before launching the apps you want to record. This makes it easier to identify each stream’s source.

## FAQ

<details>
<summary><b>Nothing is recorded</b></summary>

- Check that WaveSprig is enabled on the device the app is actually using.
- If OBS reports “Nothing playing is in the capture scope”, check the app filters and identified sources.
- Check the signal path and diagnostics under **Device details** in WaveSprig.

</details>

<details>
<summary><b>An app is never identified</b></summary>

Apps that start playing together or before capture begins can be hard to distinguish. Restart playback in just the target app, or choose **Confirm or correct sources** in the source properties.

</details>

<details>
<summary><b>The very beginning of a sound is missing</b></summary>

Filtering by app can cut off about 0.05 seconds at the start. Choose **All sound** to keep the beginning.

</details>

<details>
<summary><b>It stopped working after a driver update</b></summary>

Driver updates can remove WaveSprig, and other audio software may turn audio protection back on. Open WaveSprig and follow the prompts to enable it again.

</details>

<details>
<summary><b>How do I uninstall it?</b></summary>

Uninstall WaveSprig under **Diagnostics**, then turn audio protection back on. Remove the OBS plugin under **OBS integration**.

</details>

## Known limitations

- Exclusive mode, hardware offload and spatial audio can bypass WaveSprig and prevent capture.
- Apps that share an executable name, such as those built on `msedgewebview2.exe`, can't be told apart.
- In rare cases, WaveSprig may identify the wrong app as the source of a sound. You can correct it manually.

## License

[GPL-3.0-or-later](LICENSE)
