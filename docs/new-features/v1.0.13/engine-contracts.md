# Engine contracts for suonelo 1.0.13

Phase 02A establishes the wire contract and PCM packing boundary. This is an independent implementation; no WaveFlow code is incorporated. The existing worker remains in place until Phase 03. The verified full-source snapshot for this batch is `.agent-backups/20261205T132235Z-full-source-v1.0.13.zip`, SHA-256 `0021109e8a86989486927f05ae673672f2d00ca5d7a7693b4593f739658fcf88`.

## Current integrated behavior

`player/dto.rs` is the canonical native wire model, mirrored in `lib/ipc-types.ts`. Source bitrate/depth/rate remain source metadata. `source` describes the decoded representation; its channel layout is unknown until established. `session` describes a live opened output separately. The selected/requested device is never substituted for an observed device ID.

Each session has a monotonically allocated process-local ID, requested endpoint/exclusive setting, access (`shared` or `exclusive`), outcome (`exact`, `converted`, `shared`, `unverified`), optional accepted PCM format, format evidence, processing list, decoder precision capability and unity-gain policy. Accepted format includes sample rate, channel count/order, whether layout is observed/inferred/unknown, valid bits, container width, signed-integer/float representation and packed/MSB/LSB alignment. A null accepted format means unknown; it must not be filled from the request. Session IDs are not persisted across application launches.

Legacy native opens currently establish shared/exclusive access but do not supply complete hardware readback. Their accepted format and observed endpoint remain null, evidence is unknown, and exclusive outcome is unverified. The UI shows source format independently and output Unknown, with Exclusive, format unverified where applicable. Session `unityGain` still locks volume on that exclusive path. An exact badge requires exact outcome, observed format, proven decoder precision, unity gain and no processing. Those fields do not themselves establish end-to-end digital sample equality; hardware qualification remains a separate release gate.

FLAC decoding currently passes through f32 and `f32_to_i32_exact` caps its scale at 30. IEEE f32 cannot retain every integer above 24 valid bits. Therefore only lossless, non-preview input at at most 24 bits is decoder-exact-capable, and higher precision carries `decoder_precision_unverified`. This phase does not repair or qualify that decoder route. MP3 remains a lossy processed source. Source float representation uses 32-bit storage; it is not a promise of 32-bit source fidelity.

Closing a sink invalidates its shared session descriptor before opening a replacement. A same-format adjacent track may reuse a session ID, but never a transport generation. Output replacement uses the shared `PlayerCheckpoint` representation to seek the retained decoder to the checkpoint before reopening. That position is currently an estimate, not an audible clock.

## Ordering and identity

Three counters have distinct purposes:

- `commandId` is assigned under the command-queue mutex when enqueuing a serialized transport command. It orders Load, TogglePause, Seek, Step, Stop, SetOutput and Shutdown. A transient gain update does not enter that queue and has no transport command ID.
- `generation` identifies a continuous content epoch. Load, Seek and output replacement advance it; track transitions, valid Step and Stop/end-of-queue advance it as well. Pause/resume within an existing stream preserves it. Reopening from idle advances it when the selected track is installed. Shutdown transitions through idle. A failed operation keeps its attempted generation and reports an error rather than reviving an old session.
- `revision` increments under the snapshot mutex each time a snapshot is published or returned. This orders snapshots within the same command/generation, including persistent volume and Loading/Playing publications that can be delivered out of order.

Every snapshot/tick carries job/file track identity and generation; ticks also carry command ID. Generation plus queue/index/track changes are committed together under one snapshot lock, including loading and automatic boundaries. A volume snapshot taken while a Load/Step open is blocked therefore has the new target identity coherently. Old ticks need an exact command/generation/track match. A snapshot with an older revision, command ID or generation is rejected; identity cannot change within the same generation. UI action/seek sequence guards reject superseded replies. Track changes retire pending seek previews, so an old seek cannot keep the new track's timeline at its old draft position.

This phase still executes queued commands sequentially and does not cancel a slow open or coalesce native seeks. Phase 03 must attach the accepted command/generation token to asynchronous decoder and device results, resolve superseded callers explicitly, and check the live token before installing any result. Snapshot publication order complements those checks; it does not replace them.

## Presentation clock

`PresentationClockDto` carries quality, optional source-frame position/rate, accepted/submitted frames, rendered frames, measured downstream queue and converter delay. Units are frames, not interleaved samples or bytes. Frame counters use the negotiated device rate, except `sourceFrame` and `sourceSampleRate`, which refer to the source. The device owner provides measurements and a content ledger maps them back to source frames across track/conversion boundaries.

- `device`: a measured device-position clock, mapped through the content ledger and known downstream/converter latency.
- `rendered_minus_queue`: measured content frames consumed by the renderer less measured downstream queued frames and converter delay, mapped to source position.
- `estimated`: an explicitly bounded timing/padding estimate; diagnostics must retain the estimation method and uncertainty.
- `unknown`: insufficient measured or bounded inputs. Missing fields remain null.

All existing sinks currently publish Unknown with null clock inputs. `positionMs` remains the incumbent decoder-progress estimate for compatibility. A seek acknowledgement is a decoder/transport result, not an audible arrival timestamp. No tick or checkpoint in this phase claims measured presentation. Synthetic underrun silence must never advance source-frame progress when Phase 03 introduces render counters. Clamp mapped source progress to the active track and preserve a generation-specific origin after seek.

## Gain and packing

`player_set_transient_volume(volume)` directly updates the atomic saved/shared target and returns `PlayerGainAck` containing generation, track, session ID, requested/clamped volume and effective gain. It clones no queue, writes no settings and emits no full snapshot. Final pointer release, keyboard and mute use the existing persistent command. The UI retains one pending latest value while a request is in flight and persists the final value once.

The backend gain binding contains callback, session ID and unity policy together under one mutex. Applying the gain callback, installing a new callback/policy and retiring it serialize on that lock. No snapshot lock is held during a native callback; no lock nesting/inversion is introduced. Thus a delayed exclusive unity update cannot apply unity to a newly installed shared callback. Exact/unprocessed gain stays unity while the user's saved shared target is retained. Acknowledgements never replace transport snapshots in the UI.

`GainPolicy::Preserve` versus `GainPolicy::Shared` selects processing explicitly at every platform packer call. Integer storage alone does not imply unity. WASAPI session volume is the single gain owner when available; its software input remains unity. Core Audio/ALSA shared packing applies software gain even for integer targets. Render-time gain ramps and bounded queues remain Phase 03 work.

The canonical packer scales source valid precision to target valid precision before applying container alignment. The four reproduced 16-to-low-aligned-24-in-32 cases now map `1 -> 256`, `-1 -> -256`, `32767 -> 8388352`, `-32768 -> -8388608`. Tests also cover native widths, widening/narrowing, signed single bits, packed and both 32-bit alignments, all shared integer gain paths, float input, channel order, partial frame slices and untouched output tails. These prove the software packing boundary only.

## Exact Phase 03 transport/output handoff

The following signatures and ownership rules are the agreed implementation target, not unused production declarations. Transport and native-output owners implement their respective sides, then integrate them before the lifecycle owner starts. Keep the current `AudioSink` compatibility trait until both sides compile together.

```rust
struct TransportToken { command_id: u64, generation: u64, track: PlayerTrackIdentity }
struct BlockHeader {
    token: TransportToken,
    session_id: u64,
    source_frame_origin: u64,
    source_frames: u32,
    device_frames: u32,
    format: NegotiatedPcm,
}
enum PcmStorage { Integer(Box<[i32]>), Processed(Box<[f32]>) }
struct PcmBlock { header: BlockHeader, storage: PcmStorage }
struct WriteProgress { accepted_device_frames: u32 }
struct RenderMeasurement {
    session_id: u64,
    generation: u64,
    submitted_frames: u64,
    rendered_content_frames: u64,
    downstream_queue_frames: Option<u64>,
    converter_delay_frames: u64,
    period_frames: u32,
    device_position_frames: Option<u64>,
    measured_at: std::time::Instant,
}
trait DeviceSession {
    fn render(&mut self, block: PcmBlockView<'_>, control: &ControlSignal)
        -> Result<WriteProgress, SinkError>;
    fn measurement(&self) -> RenderMeasurement;
    fn pause(&mut self) -> Result<(), SinkError>;
    fn flush(&mut self, token: TransportToken) -> Result<(), SinkError>;
    fn close(self: Box<Self>) -> Result<ReleaseReport, SinkError>;
}
impl ControlSignal {
    fn interrupt(&self); // advances control epoch, signals the backend wait primitive
    fn is_cancelled(&self, token: TransportToken) -> bool;
}
impl OutputOwnerHandle {
    fn open(&self, request: OutputRequest, token: TransportToken)
        -> Reply<AcceptedSession>;
    fn release(&self, session_id: u64, token: TransportToken) -> Reply<ReleaseReport>;
}
```

`NegotiatedPcm` is the accepted format plus exact/processed policy, established before block publication; it must not be guessed from source metadata. Use integer samples plus valid precision on a proven exact route and processed f32 on a converted route. Preserve source-frame mapping through a single converter, including its delay and tail. `PcmBlockView` borrows a slot and the unaccepted offset; it never allocates or owns a growing vector. Configure a bounded SPSC slot pool before rendering. The decoder owns a producer slot until publication; the output owner returns it only after all accepted frames are accounted for. A partial write retains its tail across pause, while a superseding generation discards that tail deliberately. Header counts distinguish source frames from device frames after conversion. Never count underrun silence as content.

The native output owner opens, initializes, renders, stops, restores and destroys its stream on the platform-required owner thread. Transport submits intents, owns queue/user intent and serializes command replies; it never transfers an active native handle between arbitrary Tauri blocking workers. Decoder owns file/codec/seek state and feeds the slot ring. Native callbacks read preallocated data/atomics only: no allocation, mutex, IPC or settings work.

A control command must wake both ring producers and native readiness waits immediately:

- WASAPI waits for either the device event or a separate control event (`WaitForMultipleObjects`), then checks token/shutdown before buffer access.
- Core Audio's producer wait observes ring space or control; callback signaling uses an appropriate nonblocking wake primitive. Never block the render callback or poll a full ring with sleeps.
- ALSA uses nonblocking PCM plus poll descriptors combined with a control FD/event; a full device wait must observe either readiness or control. Recoverable driver errors still recheck the token before retry.

`ControlSignal::interrupt` is called after publishing command/admission state and before awaiting any reply. Owner shutdown first invalidates admission/tokens, signals every device/ring wait, stops callbacks/writes on the owner thread, restores hardware and releases the session, returns slots, then joins output/decoder workers and resolves every pending caller (completed, failed or superseded). Never join a producer while its consumer can leave it blocked on a full ring. Do not clear cancellation just because one FIFO pass finished. Stop-during-open and shutdown-with-full-ring need fake-owner regressions before cutover.

## Lifecycle handoff after transport/native integration

The existing public `Player::checkpoint()` and shared `PlayerSnapshot::checkpoint()` return `PlayerCheckpoint { generation, track, positionMs, clock, device, bitPerfectRequested }`. Previous-track threshold logic and actual output replacement consume this representation now. A measured `clock.sourceFrame` takes priority for replacement; otherwise the explicitly unknown-clock millisecond estimate is used. No unused sleep API has been installed in this phase.

The lifecycle owner implements these exact facade entry points after the split is integrated:

```rust
fn suspend_for_sleep(&self, cycle: u64) -> Result<PlayerCheckpoint>;
fn restore_paused_after_wake(&self, cycle: u64, checkpoint: PlayerCheckpoint)
    -> Result<PlayerSnapshot>;
```

`suspend_for_sleep` closes admission once per cycle, invalidates in-flight opens, obtains the latest presentation checkpoint from the output owner (or retains explicitly estimated/unknown quality), records queue/index and user intent in the transport, interrupts blocked writes, then waits for device stop/restoration/release. The acknowledgement confirms release, not just command enqueue. Repeated calls for the same cycle return the same checkpoint. Shutdown uses the same internal checkpoint/release operation before joining, while ordinary pause may retain the device.

`restore_paused_after_wake` accepts only the matching outstanding cycle and generation/track/selected-output intent. It leaves the same queue/track at the checkpoint paused, with no live session. Duplicate/older wakes and late opens cannot restart playback. A newer stop, manual load, seek or device choice supersedes the checkpoint. Explicit Play reopens/negotiates on the owner thread, seeks/primes the saved source frame and only then renders. If a pinned endpoint is absent, keep the track/position and report the issue. The application lifecycle owner coordinates queue/Explore admission separately; it does not create another audio clock.

## Validation and remaining gates

Focused Rust tests cover packing, session truthfulness, 32-bit decoder eligibility, typed recorded-session/clock replay, coherent generation/identity while Load/Step opens are blocked, callback-policy replacement races, small acknowledgements and existing player/decoder behavior. `scripts/test-player-contracts.mjs` executes the actual transpiled hook/control modules in an isolated VM with controlled IPC completions; it tests late ticks/snapshots/actions/seeks, volume coalescing/final persistence and source/output/unity display. It does not claim browser or hardware rendering coverage.

Device readback, ownership rollback, converted output, device/render clocks, ring/control wake replacement, audible seek/gain latency, render-time ramps, hardware sample capture, suspend integration and the full engine cutover are future integration/qualification work. Windows x64 automated checks do not establish macOS/ALSA runtime behavior. The old browser UX harness remains unqualified as recorded in baseline validation; no stalled check is treated as passing.
