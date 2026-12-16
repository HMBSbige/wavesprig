protection-on = Audio protection: on (Windows default; loads only Microsoft-signed components)
protection-off = Audio protection: off (DisableProtectedAudioDG = 1)
dll = APO DLL: { $path } ({ $signature })
dll-unknown-signature = APO DLL: { $path } (signature unknown)
dll-missing = APO DLL: { $path } (not found; assessed as unsigned)
with-problem = { $line }; { $problem }
registration = Component registration: { $clsid } → { $path }
registration-proxy = Component registration: { $clsid } hosting { $hosted } → { $path }
registration-none = Component registration: not registered
pending = Unfinished { $operation } operation. The next change rolls it back first.
last-operation = Last operation: { $summary }
endpoints = Playback devices:
endpoint = { $id } { $name }
endpoint-default = { $id } { $name } [default]
endpoint-unlisted = (not listed by Windows)
endpoint-unnamed = (unnamed playback device)
assessment-ready = Can be enabled
assessment-unsupported = Not supported. { $reasons }.
assessment-enabled = Enabled
assessment-overridden = Overridden: WaveSprig is no longer in the effect chain. You can enable it again.
assessment-drifted = Enabled, but the effect chain has { $count ->
        [one] one outside change
       *[other] { $count } outside changes
    }
assessment-unrecorded = WaveSprig is in the effect chain but has no deployment record
plan-endpoint = Playback device: { $id } { $name }
plan-verdict = Verdict: { $summary }
plan-changes = Planned changes, in order:
plan-change = { $key }: { $old } → { $new }
plan-diffs = Differences since enabling:
plan-diff = { $key }: expected { $expected }, found { $actual }
key-effect = { $name } (PID { $pid })
key-composite-effect = Composite { $name } (PID { $pid })
key-sfx-modes = SFX processing modes
value-none = (none)
value-binary = <{ $size ->
        [one] 1 byte
       *[other] { $size } bytes
    }>
value-other = <type { $kind }, { $size ->
        [one] 1 byte
       *[other] { $size } bytes
    }>
read-failed = Couldn't read the deployment state: { $error }
