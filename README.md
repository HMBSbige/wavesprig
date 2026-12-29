<div align="center">

<img src="assets/icon.svg" width="96" alt="">

# WaveSprig

**听你所爱，录其本真**

简体中文 · [English](README.en.md)

![Windows 11 x64](https://img.shields.io/badge/Windows%2011-x64-0078D4) [![GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-3DA639)](LICENSE)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/monitor-zh-dark.png">
  <img src="docs/images/monitor-zh-light.png" width="820" alt="WaveSprig 正在监测耳机：游戏和 Discord 已录入，音乐和浏览器不在录音范围内">
</picture>

</div>

WaveSprig 在虚拟环绕、均衡器等设备音效生效前采集声音，可按应用分轨送入 OBS，也可直接录成 WAV。

```mermaid
flowchart LR
    A["游戏 · 语音 · 音乐"] --> W(["WaveSprig"])
    W --> E["设备音效<br>虚拟环绕 · 均衡器"] --> H["你听到的声音"]
    W -. 复制一份 .-> R["OBS 音轨 · WAV 录音"]
```

## 特点

- **不影响监听**：原有音效照常工作，播放不增加缓冲。即使 OBS 或 WaveSprig 卡住或退出，播放也不会中断。
- **按应用分轨**：每个 OBS 音源可独立筛选应用、调整混音。
- **录音单独处理**：将环绕声缩混为立体声、调整增益或限幅，都只影响录音。
- **可撤销**：停用或卸载时恢复原有音效，保留驱动和用户后续对音效链的更改。

## 要求

- Windows 11（x64）
- OBS Studio 33.0.0 或更高版本（可选）

> [!IMPORTANT]
> WaveSprig 没有微软签名，需要关闭 Windows 的“音频保护”才能工作。关闭后，其他未签名的音频组件也能加载，部分受版权保护的内容可能无法播放。卸载 WaveSprig 后可以重新开启。

## 开始使用

1. 打开 `wavesprig.exe`，在“诊断与恢复”中关闭音频保护。
2. 选择要录制的播放设备，点击“启用”，再按提示重启音频服务。重启时所有声音会中断几秒。

**使用 OBS**

1. 在“OBS 集成”中安装插件，重启 OBS。
2. 添加“WaveSprig 分流音频”音源，选择同一播放设备。

> [!TIP]
> 如果 OBS 也在采集同一设备的“桌面音频”，请将其静音或移除，避免重复录音。

**本机录音**

点击“混音 WAV”选择格式和文件夹，再点“开始录音”。可同时保存混音和各音频流的原始 WAV。

## 分开录制不同的应用

在 OBS 中为每组应用添加一个 WaveSprig 音源，在音源属性中指定或排除应用，再到“高级音频属性”分配音轨。配置后可关闭 WaveSprig。

<div align="center">
<img src="docs/images/obs-zh.png" width="600" alt="OBS 音源属性中的采集范围：只录入 Discord.exe">
</div>

| OBS 采集范围 | 录入的声音 |
| --- | --- |
| 全部声音（默认） | 该设备上经过 WaveSprig 的所有声音，无需识别来源 |
| 指定应用 | 仅名单内的应用 |
| 排除应用 | 名单外的应用 |
| 逐流选择 | 仅勾选的音频流；应用重新打开音频流后需重新勾选 |

在音频分流点，Windows 不直接提供每条音频流所属的应用。按应用筛选时，WaveSprig 根据来源识别结果决定是否录入：

- **已确认**：按该应用是否在名单内筛选。
- **推测**：根据音量变化推断来源。勾选“采用推测结果”才按推测的应用筛选，判断错误可能导致误录或漏录。
- **未知或未采用推测**：所有候选应用都符合规则才录入。可在 WaveSprig 中试听并手动确认来源。

“本机采集”右侧的菜单只控制本机录音，不影响 OBS。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/scope-zh-dark.png">
  <img src="docs/images/scope-zh-light.png" width="720" alt="在 WaveSprig 的采集范围中选择指定应用，勾选 Discord.exe 和 Game.exe">
</picture>
</div>

建议先打开 OBS，再启动要录制的应用，这样更容易识别声音来源。

## 常见问题

<details>
<summary><b>录不到声音</b></summary>

- 检查应用实际使用的播放设备是否已启用 WaveSprig。
- 若 OBS 提示“正在播放的声音都不在采集范围内”，检查筛选规则和来源识别结果。
- 在 WaveSprig 的“设备详情”中检查信号路径和诊断信息。

</details>

<details>
<summary><b>总是认不出某个应用</b></summary>

多个应用同时开始播放，或在采集前就已播放时，来源可能难以区分。让目标应用单独重新播放，或在音源属性的“确认或更正来源”中手动指定。

</details>

<details>
<summary><b>声音的开头缺了一小段</b></summary>

按应用筛选可能丢失开头约 0.05 秒的声音。需要保留开头时，选择“全部声音”。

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

- 独占模式、硬件加速和空间音频可能绕过 WaveSprig，导致录不到声音。
- 可执行文件名相同的应用（如多个使用 `msedgewebview2.exe` 的应用）无法区分。
- 极少数情况下会认错声音的来源，可以手动更正。

## 许可证

[GPL-3.0-or-later](LICENSE)
