# WaveSprig 架构

WaveSprig 在 Windows 共享模式的播放链上复制每条音频流。复制发生在系统混音和设备音效处理之前。这样，即使耳机里同时播放着游戏和语音，且开启了虚拟环绕，OBS 也能单独录下不带虚拟环绕的游戏声。

## 音频路径

```mermaid
flowchart LR
    A[应用音频流] --> W[WaveSprig APO]
    W --> S[原有流效果] --> M[系统混音与后续音效] --> D[播放设备]
    W -. 按流复制 .-> H[(端点共享内存)]
    H --> O[OBS 音源]
    H --> R[电平预览与 WAV 录音]
```

分流点位于播放端点的第一个流效果（SFX）之前。这里的「原声」指到达分流点的声音；游戏自身做过的混响或均衡已经包含在内。

每个 OBS 音源和桌面应用都直接读取共享内存，各自选择音频流、对齐时间线并混音。桌面应用不负责转发音频，关闭它不会中断 OBS 采集。

## 设计约束

- **播放不等录制。** 分流代码在实时回调中不分配内存、不加锁、不等待。共享内存不可用时，跳过分流，继续处理播放音频。
- **接收端互不阻塞。** 每个接收端以只读方式映射共享内存，在自己的进程里记录读取位置。一个接收端落后到数据被覆盖时，只有它会丢失这段音频。
- **识别失败不扩大采集范围。** 按应用筛选时，无法判定是否符合规则的流不参与混音。只有选择「全部」时，才会不经筛选录入所有流。

## 模块与依赖

下表省略了模块名中的 `wavesprig-` 前缀。

| 职责 | 模块与边界 |
| --- | --- |
| 播放与分流 | [apo](../crates/wavesprig-apo) 运行在音频引擎内。收发双方通过 [shm](../crates/wavesprig-shm) 映射共享内存，遵循 [transport](../crates/wavesprig-transport) 定义的广播协议。 |
| 采集与混音 | [obs](../crates/wavesprig-obs) 和桌面应用的服务层 [control](../crates/wavesprig-control) 共用 [session](../crates/wavesprig-session)，但各自创建采集会话。 |
| 接收逻辑 | `session` 连接 Windows 音频会话与接收引擎。[identify](../crates/wavesprig-identify) 判定哪些流可以录入，[capture](../crates/wavesprig-capture) 对齐各流并调用 [dsp](../crates/wavesprig-dsp) 处理音频。 |
| 部署与恢复 | `control` 以管理员权限启动 `wavesprig.exe --setup`，由 [setup](../crates/wavesprig-setup) 执行部署。[deploy](../crates/wavesprig-deploy) 决定如何修改和恢复效果链，[win](../crates/wavesprig-win) 负责读写系统状态。`win` 和 `apo` 共用 [registration](../crates/wavesprig-registration) 查询原效果的注册。 |
| 应用更新 | `control` 从 GitHub Releases 检查并安装新版本，网络请求由 `win` 提供；`apo`、`obs` 和 `setup` 不联网。更新只替换程序本身，APO 和 OBS 插件仍由用户在新版中更新。 |

## 关键设计决策

### 为什么要托管首个 SFX？

首个 SFX 参与应用音频格式的协商。把独立的音频处理对象（APO）插到最前面，会改变原 SFX 收到的格式，进而可能改变监听效果。

WaveSprig 占用首个 SFX 的位置，在内部调用原 SFX，让它继续决定格式和输出。由于原 SFX 可能直接改写输入缓冲区，WaveSprig 必须先复制，再调用。位置上原本没有效果时，WaveSprig 直接透传输入。

首个流效果在哪个位置，取决于驱动：有的设备只认旧式的 LFX，有的设备只要存在新式效果就忽略 LFX。WaveSprig 不去猜测，而是接管每个可能的位置，分别托管原有效果。设备没有任何新式效果时只接管 LFX，因为新增 SFX 会让 Windows 忽略设备原有的旧式音效。

### 来源不唯一时，如何决定是否录入？

分流点能区分音频流，却不能直接得知每条流属于哪个应用。接收端结合流的活动情况和 Windows 音频会话缩小候选范围。采集规则关心的是这些候选是否都允许录入。

例如，只录游戏和语音时，一条流如果只可能来自这两个应用，就可以录入。如果浏览器也是候选，而它不在名单里，就暂不录入。用户可以确认来源，也可以显式允许使用推测结果。

### 为什么停用时不直接还原备份？

启用之后，驱动更新或用户操作都可能改变效果链。直接写回旧配置会抹掉这些改动。停用时，`deploy` 比较启用前、启用后和当前的配置，只撤销 WaveSprig 自己的改动。部署中途被打断时，则依据事务日志恢复。
