# Classic streaming STT

A native process plugin can receive the captured audio of the current Classic utterance and return its transcript to the usual Classic pipeline. The user selects the provider in the same STT field. The host continues to own capture, activation, pre-roll, VAD and text routing.

## Enable the extension

Use SDK `jarvis_plugin_sdk::streaming_stt` with the `process` feature. Use the existing `process::serve_rpc` entry point and manifest `"kind": "rust", "api": 2, "provides": ["stt", "stt_stream"]`. Implement `stt.transcribe` for WAV compatibility. That path still applies to calls outside Classic and hosts without this extension. `local_stt` can additionally describe providers running on the station or LAN.

The optional extension is versioned independently of process RPC v2. An older host ignores the new capability and uses `stt.transcribe`. A new host uses WAV for API 1, Lua, built-ins, and process plugins without `stt_stream`. Realtime voice providers keep their existing API.

## Requests and responses

| RPC | Input and successful result | RPC limit |
|---|---|---:|
| `stt.stream.open` | `Open` → `OpenReply` | 2 s |
| `stt.stream.feed` | `Audio` → `Ack` | 2 s |
| `stt.stream.end` | `End` → `Final` | 4 s |
| `stt.stream.cancel` | `Cancel` → JSON null | 500 ms, best effort |

Send requests and replies as JSON objects with named fields. The only exception is the successful `Cancel` reply, which must be JSON `null`. Classic rejects positional arrays, even if the values appear in the same order as the SDK fields.

- `Open` contains a nonzero numeric session ID, version, format, rate, channel count, limits, model and language. Call `Open::supported()` to check the v1 offer. An accepted response is `{"status":"ready","session":1,"version":1}`. Reply `{"status":"unsupported"}` without opening a session to select WAV for that utterance. A timeout, malformed reply or other error fails the turn.
- V1 offers signed PCM16 LE mono at 16 kHz using standard padded base64. `Audio` contains `session`, `offset` in samples, `samples`, and `pcm`. Frames contain 1–1600 samples, with no alignment requirement. V1 limits the complete utterance to 736,000 samples. Use `Audio::decode(&offer, expected_offset)` before handing the data to a decoder. It checks the offer as well as the frame and returns `unsupported_offer` for unsupported protocol versions or audio settings. Advance the offset only after accepting the frame. Acknowledge with the session ID and cumulative `received` samples.
- `End` contains `session` and total `samples`. Return `Final {session, samples, text}` as the RPC result. Empty text means successful silence. UTF-8 text is limited to 16 KiB. The text can be consumed by Classic exactly once. The host does not treat text in any other callback as output from this interface.
- `Cancel` is idempotent. Release the utterance, invalidate any running finalization and reject late input. A provider may accept more than one simultaneous session but must separate them by ID, or reject a busy open explicitly as an RPC error. Bound compute, memory and speech duration on the provider side.

Validate a `stt.stream.feed` request against the accepted offer and the provider's current offset before queuing its samples:

```rust
use jarvis_plugin_sdk::{Value, streaming_stt as stt};

fn decode_frame(params: Value, offer: &stt::Open, received: u32) -> Result<Vec<i16>, String> {
    if !params.is_object() {
        return Err("invalid_request".into());
    }
    let frame: stt::Audio = serde_json::from_value(params)
        .map_err(|_| "invalid_request")?;
    Ok(frame.decode(offer, received)?)
}
```

The provider owns its decoder state. Feed should quickly admit audio to a bounded worker queue. Do not wait for decoding or I/O in a mutex shared by sessions. An RPC error should contain a small diagnostic string such as `busy`, `invalid_frame_length` or `unexpected_offset_or_session`. Treat a timeout or process shutdown as terminal for the affected session. Release its resources. Only an explicit Unsupported reply to Open selects WAV. After Ready, Classic sends each admitted PCM block once.

## Lifetime

Classic evaluates speech in 20 ms frames (320 samples at 16 kHz). A microphone callback may supply part of a frame or several frames. Classic keeps an incomplete frame until more audio arrives. This keeps speech detection independent of callback size. The RPC frame size can still vary from 1 to 1,600 samples.

The host can mark upcoming audio as possible wake-word or speaker echo. The mark starts with the next captured samples, even if older audio is still queued or a VAD frame is only partly filled. If two packets mark overlapping spans, Classic treats the audio as echo until both spans end.

Marked audio cannot start speech or confirm a single voiced frame. If echo follows that frame, Classic returns the frame to the pre-roll and keeps any earlier pending result. A confirmed utterance continues on its existing stream.

Classic can open the first stream at VAD onset and send the retained pre-roll immediately. If an earlier final is pending, Classic holds a new candidate in the VAD buffer. A second voiced frame confirms the candidate. A rejected candidate leaves the earlier stream intact. A confirmed candidate invalidates an earlier final that Classic still has not accepted and sends its own pre-roll once.

| Current state | Input | Host behavior |
|---|---|---|
| Negotiating | Ready with matching ID and version | Send PCM in order from offset zero |
| Negotiating | Unsupported | Use WAV once with the existing WAV timeout |
| Receiving | VAD accepts the end of speech | Start the five-second finalization budget, drain admitted PCM, and send End |
| Receiving or finalizing | Overflow, bad ACK, or missed deadline | Report an error and request Cancel |
| Finalizing | Matching final before the deadline | Pass its text once to Classic |
| Receiving or finalizing | Close, explicit interruption, or confirmed new speech | Discard the invalidated result and request Cancel |
| Terminal | Late or duplicate reply | Discard it |

Classic must accept the final text within five seconds of VAD End. This includes any remaining wait for Open, queued PCM, Feed acknowledgements, End and delivery to Classic. A final that reaches Classic at or after the deadline expires, even if the provider replied earlier. WAV keeps its own timeout.

When a turn fails or is cancelled, Classic reports the outcome immediately and allows up to 500 ms for cleanup. All dialogs sharing the same process connection wait for that cleanup before the next Open. After a restart, the next utterance can use the new connection. If the connection closes while Classic waits for a session slot or the next PCM frame, the stream worker releases its resources immediately. Classic reports `stream_disconnected` when it finalizes that utterance. It never replays audio on the new connection. If the process is down at speech onset, the turn fails with `stream_unavailable`.

## Queue limits

- Capture holds up to 64 messages and 736,000 samples in total. On overflow Classic discards the incomplete utterance and queued audio. It waits for the configured silence interval before listening for the next command in the same dialog. An accepted `say` request drops earlier audio, including any incomplete frame. Classic keeps audio queued after the request.
- Pre-roll preserves the start of a command spoken over the wake response. When a long echo pushes this buffer above 2.4 seconds, Classic retains the most recent 2.1 seconds. This leaves at least half the stream queue for speech and avoids moving audio on every frame.
- Each stream allows up to 76,800 unacknowledged samples (4.8 seconds), including pre-roll, the frame in flight and the partial tail. Classic sends the first frame immediately. While waiting for acknowledgements it combines short callbacks into frames of up to 1,600 samples and flushes any tail before End. Exceeding the limit fails that utterance with `stream_queue_overflow`.

Debug logs include capture queue samples, admitted and acknowledged PCM samples, RPC count, time to the first ACK, and the unacknowledged audio at VAD End. Queue durations show the amount of PCM at 16 kHz. Use provider telemetry to measure decoder time. Logs omit PCM, transcripts, session IDs, and provider error payloads.

## Verify without a device

The [probe provider](../jarvis/plugin-sdk/examples/classic_stream_probe.rs) shows a complete SDK dispatch with no model or network. On Linux, run the SDK tests and pass the compiled probe to the Classic process tests:

```sh
cargo test --manifest-path jarvis/Cargo.toml -p jarvis-plugin-sdk --features process
cargo build --manifest-path jarvis/Cargo.toml -p jarvis-plugin-sdk --features process --example classic_stream_probe
JARVIS_STREAM_STT_TEST_PLUGIN="$PWD/jarvis/target/debug/examples/classic_stream_probe" \
    cargo test --manifest-path jarvis/Cargo.toml -p jarvis classic_native -- \
    --include-ignored --skip classic_native_external_provider
```
