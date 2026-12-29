list-separator = ；
reason-separator = ；
sentence-separator = {""}
error-with-code = { $detail }（错误码 { $code }）

reason-no-effect-store = 端点没有效果存储（FxProperties），不新建注册表键就无法部署
reason-effects-disabled = 该端点的音效已被停用
reason-unrecognized-value = 效果属性 { $key } 的类型或内容无法识别（类型码 { $kind }）
reason-signature-invalid = APO DLL 的签名无效或文件已被改动
reason-signature-rejected = Windows 的音频保护只允许加载带微软签名的组件，WaveSprig 没有这种签名，需要先关闭音频保护
reason-hosted-effect-missing = 要托管的音效 { $clsid } 没有注册，或其 DLL 不存在

signature-unsigned = 未签名
signature-invalid = 签名无效
signature-third-party = 非微软签名
signature-microsoft = 微软签名

operation-enable = 启用
operation-disable = 停用
operation-uninstall = 卸载
operation-update = 更新组件

service-running = 运行中
service-stopped = 已停止
service-pending = 正在切换
service-unknown = 未知

deploy-refused = 端点不满足启用条件：{ $reasons }。
deploy-conflict = 执行中发现外部改动，操作已停止。
deploy-store = 读写注册表失败：{ $error }。
deploy-state = 部署状态无法读取：{ $error }。
deploy-recovery-incomplete = 上次中断的操作没能回滚完。日志已保留，下次操作会继续：{ $error }。
rollback-complete = 已做的改动已回滚。
rollback-kept = 已做的改动已回滚，{ $count } 处已被他人改动的值保持不动。
rollback-incomplete = 回滚没有完成。日志已保留，下次操作会继续：{ $error }。

protection-deployed = 仍有 { $count } 个播放端点启用了 WaveSprig，需要先停用
protection-pending = 有未完成的部署操作，需要先恢复
protection-not-restarted = 音频服务在移除 WaveSprig 之后还没有重启，可能仍会加载它，需要先重启音频服务
protection-restart-unknown = 无法确认音频服务在移除 WaveSprig 之后是否重启过：{ $error }
protection-refused = 不能开启音频保护：{ $reasons }。

# 以下原因嵌在句中，不加句号。

retain-loaded = APO DLL 仍被音频引擎或其他进程加载
retain-load-unknown = 无法确认 APO DLL 未被加载：{ $error }
retain-not-restarted = 音频服务在移除引用之后还没有重启，可能仍缓存着含 WaveSprig 的旧效果链
retain-restart-unknown = 无法确认音频服务在移除引用之后是否重启过：{ $error }

exit-success = 成功
exit-failed = 失败
exit-usage = 参数错误
exit-not-elevated = 没有管理员权限
exit-refused = 不满足操作的前提
exit-conflict = 执行中发现外部改动，已回滚
exit-store = 读写注册表失败
exit-busy = 另一个部署操作正在进行
exit-invalid-argument = 参数无效
exit-invalid-dll = APO DLL 无效
exit-service-failed = 重启音频服务失败
exit-restart-required = 需要重启音频服务后再次卸载

output-audio-restarted = 音频服务已重启。
output-already-enabled = 已是启用状态，组件注册与读者登记已核对。
output-enabled = 已启用。重启音频服务后完全生效。
output-nothing-to-disable = 该端点上没有需要移除的内容。
output-disabled = { $merge ->
    [restored] 已停用，效果链还原为启用前的形态。
   *[reverted] 已停用：效果链在启用后被改动过，只把 WaveSprig 的条目换回它托管的原效果（或移除），其余改动保留。
}重启音频服务后完全生效；在此之前已打开的流仍可能经过 WaveSprig，不影响声音。
output-recovered = 已回滚上次中断的操作。
output-nothing-to-recover = 没有需要恢复的操作。
output-uninstall-retained = 效果链中的引用已全部移除，组件注册与 DLL 暂时保留：{ $reasons }。重启音频服务后再次卸载即可完成。
output-uninstall-leftover = 组件注册已移除，但旧版本清理失败。请重试卸载。
output-uninstalled = { $count ->
    [0] 已卸载：移除了组件注册与 DLL。
   *[other] 已卸载：移除了 { $count } 个端点上的 WaveSprig，以及组件注册与 DLL。
}
output-update-unregistered = 组件尚未注册，无需更新；启用时会安装随程序附带的版本。
output-update-current = 已注册的组件就是随程序附带的版本。
output-updated = 组件已更新为随程序附带的版本。重启音频服务后各端点才会改用新版本；在此之前旧版本照常工作，不影响声音。
output-protection = { $protected ->
    [yes] 音频保护已开启，恢复为 Windows 默认。
   *[no] 音频保护已关闭。
}重启音频服务后生效。
output-protection-unchanged = { $protected ->
    [yes] 音频保护本来就已开启，无需改动。
   *[no] 音频保护本来就已关闭，无需改动。
}
output-done = 操作已完成。
output-not-elevated = 部署进程没有获得管理员权限。
output-busy = 另一个部署操作正在进行，请稍后再试。
output-invalid-dll = APO DLL 无法使用：{ $error }。请重新安装 WaveSprig。
output-service-failed = 重启音频服务失败：{ $error }。可以稍后重试，或重启电脑。
output-usage = 部署进程不接受这些参数：{ $error }。
output-failed = 操作失败：{ $error }。

service-failure = { $step ->
    [stop] 停止
    [start] 启动
   *[restore] 恢复
} { $service } { $timeout ->
    [yes] 超时
   *[no] 失败：{ $error }
}

note-recovered = { $kept ->
    [0] 操作前先回滚了上次中断的{ $operation }操作
   *[other] 操作前先回滚了上次中断的{ $operation }操作，{ $kept } 处已被他人改动的值保持不动
}
note-install = { $reused ->
    [yes] APO DLL：{ $path }（{ $signature }，沿用已安装的副本）
   *[no] APO DLL：{ $path }（{ $signature }）
}
note-services = 服务状态：{ $states }
note-service-state = { $service } { $state }
note-stale-version = 未能删除旧版本目录 { $path }（可能仍被音频引擎加载），下次操作时重试：{ $error }
note-cleanup-deferred = 仍有未完成的事务，暂不清理旧版本
note-cleanup-failed = 未清理旧版本：{ $error }
note-restart-baseline-unknown = 无法记录重启前的音频服务进程：{ $error }。恢复保护或完成卸载前可能需要再次重启音频服务。
note-not-saved = 结果未能保存为 LastOperation：{ $error }

failure-memory-lock = 锁定流内存失败（音频引擎进程的工作集配额可能不足），该流只直通
failure-slots-exhausted = 64 个流槽已全部占用，新的流只直通
failure-unsupported-format = 流的采样格式不是 float32 或超出支持范围，该流只直通
failure-block-too-large = 单块帧数超过采样环容量，该块被丢弃
failure-invalid-buffer = 采样缓冲为空或未对齐，该块被丢弃
failure-internal = APO 内部错误已被捕获，该流退化为直通
failure-hosted-effect-unavailable = WaveSprig 托管的原音效无法加载：声音直通，缺少该音效的效果；录制不受影响
failure-memory-commit = 为流提交内存失败（系统内存可能不足），该流只直通
failure-unknown = 未知诊断码 { $code }（可能来自更新版本的 APO）
failure-with-hresult = { $failure }（HRESULT { $hresult }）

endpoint-active = 可用
endpoint-disabled = 已停用
endpoint-not-present = 不存在
endpoint-unplugged = 未插入

layout-stereo = 立体声
layout-surround51 = 5.1 环绕
layout-surround71 = 7.1 环绕

phase-starting = 正在启动
phase-no-endpoint = 没有默认播放设备
phase-not-enabled = 该播放设备未启用 WaveSprig
phase-waiting = 等待播放
phase-out-of-scope = 正在播放的声音都不在采集范围内
phase-receiving = 正在接收
phase-error = 出错：{ $error }
phase-stopped = 已停止

session-output-failed = 输出失败：{ $detail }
session-output-panicked = 输出端异常：{ $detail }
session-capture-panicked = 采集线程异常：{ $detail }
session-control-panicked = 控制线程异常：{ $detail }
session-timer-failed = 定时器失败：{ $detail }
session-stopped = 已停止
session-stalled = 采集线程无响应
source-missing = 共享段不存在
source-not-ready = 共享段尚未初始化
source-host-exited = 音频引擎进程已退出
source-failed = 共享段不可用：{ $detail }

attribution-confirmed = 已确认
attribution-guessed = 推测
attribution-unknown = 未知
attribution-basis-user = 由你确认
attribution-basis-exclusion = 其他应用均已排除
attribution-basis-start = 声音出现时只有这个应用开始播放
attribution-basis-levels = 电平起伏吻合，可能有误
attribution-basis-none = 无法判断来源
app-system-sounds = 系统提示音
confirm-unavailable = 当前无法确认这条流的来源。
confirm-not-saved = 上次确认未能保存：{ $error }
identify-sessions-failed = 无法读取音频会话，只录来源已确定的流：{ $detail }
identify-confirmations-failed = 无法读取与其他 WaveSprig 窗口共用的流来源确认：{ $detail }
identify-stopped = 来源识别已停止，需要识别的流都不录：{ $detail }
scope-undecided = 有 { $count } 条流来源未确认，未录入
