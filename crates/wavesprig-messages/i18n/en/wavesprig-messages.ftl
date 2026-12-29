list-separator = {"; "}
reason-separator = {". "}
sentence-separator = {" "}
error-with-code = { $detail } (error { $code })

reason-no-effect-store = The playback device has no effect store (FxProperties); enabling it would require creating registry keys
reason-effects-disabled = Audio enhancements are turned off for this playback device
reason-unrecognized-value = Unrecognized type or value for effect property { $key } (type { $kind })
reason-signature-invalid = The APO DLL signature is invalid, or the file was modified
reason-signature-rejected = Windows audio protection only lets components signed by Microsoft load, and WaveSprig isn't; turn off audio protection first
reason-hosted-effect-missing = The sound effect { $clsid } that WaveSprig would host isn't registered, or its DLL is missing

signature-unsigned = unsigned
signature-invalid = invalid signature
signature-third-party = non-Microsoft signature
signature-microsoft = Microsoft signature

operation-enable = enable
operation-disable = disable
operation-uninstall = uninstall
operation-update = component update

service-running = running
service-stopped = stopped
service-pending = changing
service-unknown = unknown

deploy-refused = This playback device can't be enabled. { $reasons }.
deploy-conflict = Another program changed the effect chain during the operation, so it was stopped.
deploy-store = Couldn't read or write the registry: { $error }.
deploy-state = Couldn't read the deployment state: { $error }.
deploy-recovery-incomplete = The interrupted operation couldn't be fully rolled back. The journal was kept, and the next operation will continue: { $error }.
rollback-complete = The changes made so far were rolled back.
rollback-kept = { $count ->
    [one] The changes made so far were rolled back; one value changed by another program was left as is.
   *[other] The changes made so far were rolled back; { $count } values changed by other programs were left as is.
}
rollback-incomplete = The rollback didn't finish. The journal was kept, and the next operation will continue: { $error }.

protection-deployed = { $count ->
    [one] WaveSprig is still enabled on one playback device; disable it first
   *[other] WaveSprig is still enabled on { $count } playback devices; disable them first
}
protection-pending = An interrupted deployment operation needs to be recovered first
protection-not-restarted = The Windows Audio service hasn't restarted since WaveSprig was removed and may still load it; restart the service first
protection-restart-unknown = Couldn't confirm that the Windows Audio service has restarted since WaveSprig was removed: { $error }
protection-refused = Audio protection can't be turned on. { $reasons }.

# 以下原因嵌在句中，不加句号。

retain-loaded = the APO DLL is still loaded by the audio engine or another process
retain-load-unknown = couldn't confirm that the APO DLL is unloaded: { $error }
retain-not-restarted = the Windows Audio service hasn't restarted since the references were removed and may still cache the old effect chain
retain-restart-unknown = couldn't confirm that the Windows Audio service has restarted since then: { $error }

exit-success = Succeeded
exit-failed = Failed
exit-usage = Invalid command line
exit-not-elevated = Not running as administrator
exit-refused = The operation's preconditions aren't met
exit-conflict = Changed by another program and rolled back
exit-store = Registry access failed
exit-busy = Another deployment operation is in progress
exit-invalid-argument = Invalid argument
exit-invalid-dll = The APO DLL is invalid
exit-service-failed = Couldn't restart the Windows Audio service
exit-restart-required = Restart the Windows Audio service, then uninstall again

output-audio-restarted = The Windows Audio service was restarted.
output-already-enabled = Already enabled. The component registrations and reader registration were verified.
output-enabled = Enabled. It takes full effect after the Windows Audio service restarts.
output-nothing-to-disable = There was nothing to remove from this playback device.
output-disabled = { $merge ->
    [restored] Disabled, and the effect chain was restored to how it was before enabling.
   *[reverted] Disabled. The effect chain had changed since enabling, so only WaveSprig's entry was put back to the effect it hosted (or removed) and the other changes were kept.
} It takes full effect after the Windows Audio service restarts. Streams opened before then may still pass through WaveSprig without affecting the sound.
output-recovered = The interrupted operation was rolled back.
output-nothing-to-recover = There was no interrupted operation to recover.
output-uninstall-retained = All references were removed from effect chains, but the component registrations and DLL were kept for now: { $reasons }. Restart the Windows Audio service and uninstall again to finish.
output-uninstall-leftover = Component registrations were removed, but cleanup failed. Retry uninstalling.
output-uninstalled = { $count ->
    [0] Uninstalled. The component registrations and DLL were removed.
    [one] Uninstalled. WaveSprig was removed from one playback device, along with the component registrations and DLL.
   *[other] Uninstalled. WaveSprig was removed from { $count } playback devices, along with the component registrations and DLL.
}
output-update-unregistered = The component isn't registered, so there's nothing to update. Enabling installs the bundled version.
output-update-current = The registered component is already the bundled version.
output-updated = The component was updated to the bundled version. Playback devices switch to it after the Windows Audio service restarts; until then, the old version keeps working without affecting the sound.
output-protection = { $protected ->
    [yes] Audio protection is on again (the Windows default).
   *[no] Audio protection is off.
} It takes effect after the Windows Audio service restarts.
output-protection-unchanged = { $protected ->
    [yes] Audio protection was already on; nothing changed.
   *[no] Audio protection was already off; nothing changed.
}
output-done = Done.
output-not-elevated = The deployment process didn't get administrator rights.
output-busy = Another deployment operation is in progress. Try again later.
output-invalid-dll = The APO DLL can't be used: { $error }. Reinstall WaveSprig.
output-service-failed = Couldn't restart the Windows Audio service: { $error }. Try again later or restart the computer.
output-usage = The deployment process rejected its command line: { $error }.
output-failed = The operation failed: { $error }.

service-failure = { $step ->
    [stop] Stopping
    [start] Starting
   *[restore] Restoring
} { $service } { $timeout ->
    [yes] timed out
   *[no] failed: { $error }
}

note-recovered = { $kept ->
    [0] Rolled back the interrupted { $operation } operation first
    [one] Rolled back the interrupted { $operation } operation first; one value changed by another program was left as is
   *[other] Rolled back the interrupted { $operation } operation first; { $kept } values changed by other programs were left as is
}
note-install = { $reused ->
    [yes] APO DLL: { $path } ({ $signature }, reused the installed copy)
   *[no] APO DLL: { $path } ({ $signature })
}
note-services = Service states: { $states }
note-service-state = { $service } { $state }
note-stale-version = Couldn't delete the old version folder { $path }, which may still be loaded by the audio engine; it will be retried next time: { $error }
note-cleanup-deferred = An unfinished transaction remains, so old versions weren't cleaned up
note-cleanup-failed = Old versions weren't cleaned up: { $error }
note-restart-baseline-unknown = Couldn't record the audio service process before restart: { $error }. You may need to restart audio again to restore protection or finish uninstalling.
note-not-saved = The result couldn't be saved as LastOperation: { $error }

failure-memory-lock = Couldn't lock stream memory (the audio engine's working set quota may be too small); the stream is only passed through
failure-slots-exhausted = All 64 stream slots are in use; new streams are only passed through
failure-unsupported-format = The stream format isn't float32 or is out of range; the stream is only passed through
failure-block-too-large = A block exceeded the sample ring capacity and was dropped
failure-invalid-buffer = A sample buffer was null or misaligned; the block was dropped
failure-internal = An internal APO error was caught; the stream fell back to passthrough
failure-hosted-effect-unavailable = The sound effect that WaveSprig hosts couldn't be loaded; sound passes through without that effect, and recording isn't affected
failure-memory-commit = Couldn't commit memory for a stream (the system may be low on memory); the stream is only passed through
failure-unknown = Unknown diagnostic code { $code } (possibly from a newer APO)
failure-with-hresult = { $failure } (HRESULT { $hresult })

endpoint-active = active
endpoint-disabled = disabled
endpoint-not-present = not present
endpoint-unplugged = unplugged

layout-stereo = Stereo
layout-surround51 = 5.1 surround
layout-surround71 = 7.1 surround

phase-starting = Starting
phase-no-endpoint = No default playback device
phase-not-enabled = WaveSprig isn't enabled for this playback device
phase-waiting = Waiting for playback
phase-out-of-scope = Nothing playing is in the capture scope
phase-receiving = Receiving
phase-error = Error: { $error }
phase-stopped = Stopped

# 以下嵌在句中，英文小写开头。
session-output-failed = output failed: { $detail }
session-output-panicked = the output crashed: { $detail }
session-capture-panicked = the capture thread crashed: { $detail }
session-control-panicked = the control thread crashed: { $detail }
session-timer-failed = the timer failed: { $detail }
session-stopped = stopped
session-stalled = the capture thread isn't responding
source-missing = shared section not found
source-not-ready = shared section not initialized yet
source-host-exited = the audio engine process exited
source-failed = shared section unavailable: { $detail }

attribution-confirmed = Confirmed
attribution-guessed = Guess
attribution-unknown = Unknown
attribution-basis-user = Confirmed by you
attribution-basis-exclusion = All other apps were ruled out
attribution-basis-start = Only this app started playing when the sound began
attribution-basis-levels = Its level changes match; this may be wrong
attribution-basis-none = The source can't be determined
app-system-sounds = System sounds
confirm-unavailable = The source of this stream can't be confirmed right now.
confirm-not-shared = The change took effect here but couldn't be shared with other apps: { $error }
identify-sessions-failed = Couldn't read audio sessions, so only streams with a known source are captured: { $detail }
identify-confirmations-failed = Couldn't sync manually confirmed audio sources: { $detail }
identify-stopped = Source identification stopped, so streams that need it aren't captured: { $detail }
scope-undecided = { $count ->
    [one] One stream has an unconfirmed source and isn't captured
   *[other] { $count } streams have unconfirmed sources and aren't captured
}
