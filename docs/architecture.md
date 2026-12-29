# WaveSprig 架构

## 音频路径

```mermaid
flowchart LR
    A[应用音频流] --> W[WaveSprig APO]
    W --> S[原有流效果] --> M[系统混音与后续音效] --> D[播放设备]
    W -. 按流复制 .-> H[(端点共享内存)]
    H --> O[OBS 音源]
    H --> R[电平预览与 WAV 录音]
```

WaveSprig 在 Windows 共享模式下、播放端点的首个流效果（SFX）之前复制每条流。应用自身添加的混响、均衡等效果已包含在录音中。

各 OBS 音源和桌面应用直接读取共享内存，独立筛选、对齐和混音。关闭桌面应用不会中断 OBS 采集。

## 设计约束

- **播放不等录制。** 控制路径负责共享内存的创建、提交和页面锁定。实时回调中的分流代码不分配内存、不加锁、不等待；分流失败不影响播放。
- **接收端互不阻塞。** 各接收端只读映射共享内存，独立维护读指针。数据被覆盖时，只有落后的接收端丢失音频。
- **更改登记不影响已有映射。** 每个端点只登记一个用户 SID。全局共享段在创建时确定权限，APO 会复用该段，接收端也持有映射句柄。

## 模块与依赖

| 职责 | 模块与边界 |
| --- | --- |
| 播放与分流 | [apo](../crates/wavesprig-apo) 运行在音频引擎内。收发双方通过 [shm](../crates/wavesprig-shm) 映射共享内存，遵循 [transport](../crates/wavesprig-transport) 定义的广播协议。 |
| 桌面界面 | [app](../crates/wavesprig-app) 使用 NSH 的 Windows 后端。界面向 [control](../crates/wavesprig-control) 发送有序命令，按最新快照更新控件。电平和设备设置分开更新，界面线程不等待音频设备或文件操作。 |
| 采集与混音 | [obs](../crates/wavesprig-obs) 和 `control` 共用 [session](../crates/wavesprig-session)，但各自创建采集会话。OBS 管理线程负责会话启停；同一设备选择下的健康会话可热切采集范围及固定设置／文件跟随设置，不必重启。 |
| 接收逻辑 | `session` 连接 Windows 音频会话与接收引擎。[identify](../crates/wavesprig-identify) 判定哪些流可以录入，[capture](../crates/wavesprig-capture) 对齐各流并调用 [dsp](../crates/wavesprig-dsp) 处理音频。 |
| 部署与恢复 | `control` 以管理员权限启动 `wavesprig.exe --setup`，由 [setup](../crates/wavesprig-setup) 执行部署。[deploy](../crates/wavesprig-deploy) 决定如何修改和恢复效果链，[win](../crates/wavesprig-win) 负责读写系统状态。`win` 和 `apo` 共用 [registration](../crates/wavesprig-registration) 查询原效果的注册。 |
| 应用更新 | `control` 从 GitHub Releases 检查并安装新版本，网络请求由 `win` 提供；`apo`、`obs` 和 `setup` 不联网。更新只替换程序本身，APO 和 OBS 插件仍由用户在新版中更新。 |

## 关键设计决策

### 首个 SFX 的格式协商

首个 SFX 参与应用音频格式协商。直接在它之前插入独立的音频处理对象（APO）可能改变它收到的格式，影响播放效果。

WaveSprig 托管首个 SFX，保留其格式协商和输出。原 SFX 可能改写输入缓冲区，因此必须先复制再调用。没有原效果时直接透传。

有的驱动只认旧式 LFX，有的在存在新式效果时忽略 LFX。WaveSprig 分别托管各候选位置的原效果。设备没有新式效果时只接管 LFX，避免新增 SFX 导致旧效果失效。

### 来源不确定时的筛选规则

分流点只能区分流，无法直接识别应用。接收端根据流的活动和 Windows 音频会话推断候选来源。按应用筛选时，只有全部候选都符合规则才录入。用户可手动确认来源，或显式允许采用推测结果。

音频共享内存对接收端只读，因此桌面端和 OBS 通过当前用户的易失性注册表项共享手动确认。确认仅对当前流有效，所有接收端退出后重新打开仍可恢复，新流不会继承。

### 停用与回滚

为保留驱动和用户后续的更改，`deploy` 比较启用前、启用后和当前配置，只撤销 WaveSprig 的改动。部署前先保存事务日志，供中断后恢复。回滚或状态保存失败时保留日志。

音频引擎可能缓存旧效果链。停用和回滚不能仅因当前链已无引用就注销组件；仍需保留的依赖与清除日志一并保存。卸载还要检查音频服务重启状态与 DLL 占用，无法排除旧链缓存或加载依赖时保留注册。
