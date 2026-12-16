<div align="center">

<img src="docs/images/icon.png" width="96" alt="">

# WaveSprig

**Hear what you love. Record what's real.**

[简体中文](README.md) · English

![Windows 11 x64](https://img.shields.io/badge/Windows%2011-x64-0078D4) [![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3DA639)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/overview-en-dark.png">
  <img src="docs/images/overview-en-light.png" width="820" alt="The WaveSprig Overview page for an enabled headset, showing the path the sound takes">
</picture>

</div>

Virtual surround and equalizers are meant for your ears, not for your stream or recordings. WaveSprig copies the sound before it reaches those effects and hands the copy to OBS or saves it as WAV. What you hear stays the same, and you can put game, voice chat and music on separate tracks.

```mermaid
flowchart LR
    A["Game · Voice chat · Music"] --> W(["WaveSprig"])
    W --> E["Your existing effects<br>Virtual surround · Equalizer"] --> H["What you hear"]
    W -. a copy .-> R["OBS tracks · WAV recordings"]
```

## Highlights

- **What you hear isn't touched.** Your effects keep working and no buffering is added. If OBS or WaveSprig freezes or quits, your sound carries on.
- **One track per app.** Each OBS source can capture only the apps you list, or everything except them, with its own mix.
- **Separate processing for recordings.** Surround downmix, gain and limiting apply only to what's recorded.
- **Fully reversible.** Disabling or uninstalling puts the original effects back and keeps later changes made by you or your drivers.

## Requirements

- Windows 11 (x64)
- OBS Studio 33.0.0 or later (optional)

> [!IMPORTANT]
> WaveSprig isn't signed by Microsoft, so Windows audio protection has to be turned off for it to work. While it's off, other unsigned audio components can load too, and some copy-protected content may not play. You can turn it back on after uninstalling WaveSprig.

## Getting started

1. Open `wavesprig.exe` and turn off audio protection under **Diagnostics**.
2. Select the playback device you want to record, choose **Enable**, then restart the Windows Audio service when prompted. All sound cuts out for a few seconds.
3. Install the plugin under **OBS integration**, then restart OBS.
4. In OBS, add a **WaveSprig Tap Audio** source and pick the same playback device.

> [!TIP]
> If OBS is also capturing Desktop Audio from the same device, mute or remove it, or you'll record everything twice.

You can record without OBS, too: start a recording under **Mix & record**, either as a single mix or with a separate file for each stream.

## Recording apps separately

Add several WaveSprig sources in OBS, choose which apps each one captures in its properties, then assign them to tracks in **Advanced Audio Properties**. Once that's set up, WaveSprig itself doesn't need to be open.

<div align="center">
<img src="docs/images/obs-en.png" width="600" alt="Capture scope in the OBS source properties, set to capture only Discord.exe">
</div>

| Capture | What's recorded |
| --- | --- |
| All sound (default) | Everything playing on the device |
| Only listed apps | Only the apps on the list |
| All except listed apps | Every app that isn't on the list |
| Selected streams | The streams you tick; tick again when an app reopens its sound |

Windows doesn't tell WaveSprig which app a sound comes from, so every stream shows how sure the match is:

- **Confirmed**: the source is clear, and your settings decide whether it's captured.
- **Guess**: its level changes match an app, but this may be wrong. Not captured unless you turn on **Use guesses**.
- **Unknown**: the exact app can't be determined. It's captured only if your settings include every app it could be. You can listen to it in WaveSprig and confirm the source yourself.

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/monitor-en-dark.png">
  <img src="docs/images/monitor-en-light.png" width="640" alt="The WaveSprig Monitor page, listing what each app is playing and whether it's captured">
</picture>
</div>

Open OBS before the apps you want to record. New sounds are then usually matched within about 0.05 seconds.

## FAQ

<details>
<summary><b>Nothing is recorded</b></summary>

- Make sure the app plays to the device that has WaveSprig enabled. Apps that follow the Windows default device move along when the default changes.
- Check the status in the source properties. "Nothing playing is in the capture scope" means no app on the list is playing, or its source hasn't been confirmed yet.
- Check the device on WaveSprig's **Overview** page and follow the advice there.

</details>

<details>
<summary><b>An app is never identified</b></summary>

When several apps play at once, WaveSprig often can't identify sound that was already playing before OBS or WaveSprig was opened, or that started at almost the same moment as another app. Restart playback in the app, or set the source yourself under **Confirm or correct sources** in the source properties.

</details>

<details>
<summary><b>The very beginning of a sound is missing</b></summary>

With a list of apps, capture starts once the source is confirmed, so about 0.05 seconds is usually missing at the start. Choose **All sound** if you need every beginning intact.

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

- Exclusive mode, hardware-offloaded and spatial audio can bypass WaveSprig. You'll hear that sound, but it can't be recorded.
- Apps that share an executable name, such as those built on `msedgewebview2.exe`, can't be told apart.
- In rare cases a sound is matched to the wrong app. You can correct it yourself.

## License

[GPL-3.0-or-later](LICENSE)

Curious how it works? See the [architecture](docs/architecture.md) (in Chinese).
