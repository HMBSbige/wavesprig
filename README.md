<div align="center">

<img src="docs/images/icon.png" width="96" alt="">

# WaveSprig

**听你所爱，录其本真**

简体中文 · [English](README.en.md)

![Windows 11 x64](https://img.shields.io/badge/Windows%2011-x64-0078D4) [![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3DA639)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/overview-zh-dark.png">
  <img src="docs/images/overview-zh-light.png" width="820" alt="WaveSprig 的概览页：耳机已启用，并显示声音经过的路径">
</picture>

</div>

虚拟环绕和均衡器是给自己听的，录进直播和视频里却未必合适。WaveSprig 在声音进入这些音效之前复制一份，交给 OBS 或录成 WAV；你听到的声音不变，还可以把游戏、语音和音乐分到不同的音轨。

```mermaid
flowchart LR
    A["游戏 · 语音 · 音乐"] --> W(["WaveSprig"])
    W --> E["原有音效<br>虚拟环绕 · 均衡器"] --> H["你听到的声音"]
    W -. 复制一份 .-> R["OBS 音轨 · WAV 录音"]
```

## 特点

- **不影响监听**：原有音效照常工作，不增加缓冲；OBS 或 WaveSprig 卡住、退出，你听到的声音都不受影响。
- **按应用分轨**：每个 OBS 音源可以只录指定的应用，或排除某些应用，各自调整混音。
- **录制侧单独处理**：环绕声缩混为立体声、增益和限幅只作用于录到的声音。
- **随时可以撤销**：停用或卸载时把原有音效放回原位，保留驱动和你之后所做的更改。

## 要求

- Windows 11（x64）
- OBS Studio 33.0.0 或更高版本（可选）

> [!IMPORTANT]
> WaveSprig 没有微软签名，需要关闭 Windows 的“音频保护”才能工作。关闭后，其他未签名的音频组件也能加载，部分受版权保护的内容可能无法播放。卸载 WaveSprig 后可以重新开启。

## 开始使用

1. 打开 `wavesprig.exe`，在“诊断与恢复”中关闭音频保护。
2. 选择要录制的播放设备，点击“启用”，再按提示重启音频服务。重启时所有声音会中断几秒。
3. 在“OBS 集成”中安装插件，然后重启 OBS。
4. 在 OBS 中添加音源“WaveSprig 分流音频”，选择同一个播放设备。

> [!TIP]
> OBS 中如果还有同一设备的“桌面音频”，请把它静音或移除，否则声音会重复。

不用 OBS 也可以录音：在“录制混音”中开始录音，可以保存混音，也可以为每条声音单独保存一个文件。

## 分开录制不同的应用

在 OBS 中添加多个 WaveSprig 音源，在各自的属性里选择录入哪些应用，再到“高级音频属性”中分到不同的音轨。设置好之后不需要打开 WaveSprig。

<div align="center">
<img src="docs/images/obs-zh.png" width="600" alt="OBS 音源属性中的采集范围：只录入 Discord.exe">
</div>

| 录入 | 录到的声音 |
| --- | --- |
| 全部声音（默认） | 这个设备上的全部声音 |
| 指定应用 | 只有名单中的应用 |
| 排除应用 | 名单之外的应用 |
| 逐流选择 | 手动勾选的声音；应用重新打开声音后要重新勾选 |

Windows 不会直接告诉 WaveSprig 一段声音来自哪个应用，所以每条声音都标有识别结果：

- **已确认**：来源明确，按你的设置录入或不录。
- **推测**：声音的起伏与某个应用吻合，但可能有误。默认不录，可以勾选“采用推测结果”。
- **未知**：无法确定是哪个应用。只有可能的应用全都在你的设置范围内才会录入，否则不录；可以在 WaveSprig 中试听，再手动确认来源。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/monitor-zh-dark.png">
  <img src="docs/images/monitor-zh-light.png" width="640" alt="WaveSprig 的监测页：按应用列出正在播放的声音，并显示哪些会被录入">
</picture>
</div>

建议先打开 OBS，再打开要录的应用，这样新出现的声音通常约 0.05 秒就能确认来源。

## 常见问题

<details>
<summary><b>录不到声音</b></summary>

- 确认应用输出到了已启用 WaveSprig 的设备。跟随系统默认设备的应用，会随默认设备改变去向。
- 查看音源属性中的状态。“正在播放的声音都不在采集范围内”表示名单里没有正在播放的应用，或它的来源还没有确认。
- 在 WaveSprig 的“概览”中查看设备状态，按提示处理。

</details>

<details>
<summary><b>总是认不出某个应用</b></summary>

多个应用同时出声时，在 OBS 和 WaveSprig 打开之前就已经在播放的声音，以及与别的应用几乎同时开始的声音，往往无法自动判断。让应用重新开始播放，或在音源属性的“确认或更正来源”中手动指定即可。

</details>

<details>
<summary><b>声音的开头缺了一小段</b></summary>

指定或排除应用时，要先确认来源才会录入，开头通常缺约 0.05 秒。需要完整的开头时，请选择“全部声音”。

</details>

<details>
<summary><b>更新驱动后不工作了</b></summary>

驱动更新可能会移除 WaveSprig，其他音频软件也可能重新开启音频保护。打开 WaveSprig，按提示重新启用即可。

</details>

<details>
<summary><b>怎样卸载</b></summary>

在“诊断与恢复”中卸载 WaveSprig，再重新开启音频保护。OBS 插件在“OBS 集成”中移除。

</details>

## 已知限制

- 独占模式、硬件加速和空间音频等播放方式可能绕过 WaveSprig，这些声音听得到但录不到。
- 可执行文件名相同的应用（如多个使用 `msedgewebview2.exe` 的应用）无法区分。
- 极少数情况下会认错声音的来源，可以手动更正。

## 许可证

[GPL-3.0-or-later](LICENSE)

想了解实现原理，请看[架构说明](docs/architecture.md)。
