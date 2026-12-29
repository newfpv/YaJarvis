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

- `Open` contains a nonzero numeric session ID, version, format, rate, channel count, limits, model and language. Call `Open::supported()` to check the v1 offer. An accepted response is `{"status":"ready","session":1,"version":1}`. Reply `{"status":"unsupported"}` without opening a session to select WAV for that utterance. A timeout, malformed reply or other error fails the turn.
- V1 offers signed PCM16 LE mono at 16 kHz using standard padded base64. `Audio` contains `session`, `offset` in samples, `samples`, and `pcm`. Frames contain 1–1600 samples, with no alignment requirement. V1 limits the complete utterance to 736,000 samples. Use `Audio::decode(&offer, expected_offset)` before handing the data to a decoder. Advance the offset only after accepting the frame. Acknowledge with the session ID and cumulative `received` samples.
- `End` contains `session` and total `samples`. Return `Final {session, samples, text}` as the RPC result. Empty text means successful silence. UTF-8 text is limited to 16 KiB. The text can be consumed by Classic exactly once. The host does not treat text in any other callback as output from this interface.
- `Cancel` is idempotent. Release the utterance, invalidate any running finalization and reject late input. A provider may accept more than one simultaneous session but must separate them by ID, or reject a busy open explicitly as an RPC error. Bound compute, memory and speech duration on the provider side.

Validate a `stt.stream.feed` request against the accepted offer and the provider's current offset before queuing its samples:

```rust
use jarvis_plugin_sdk::{Value, streaming_stt as stt};

fn decode_frame(params: Value, offer: &stt::Open, received: u32) -> Result<Vec<i16>, String> {
    let frame: stt::Audio = serde_json::from_value(params).map_err(|err| err.to_string())?;
    Ok(frame.decode(offer, received)?)
}
```

The provider owns its decoder state. Feed should quickly admit audio to a bounded worker queue. Do not wait for decoding or I/O in a mutex shared by sessions. An RPC error should contain a small diagnostic string such as `busy`, `invalid_frame_length` or `unexpected_offset_or_session`. Treat a timeout or process shutdown as terminal for the affected session. Release its resources. Only an explicit Unsupported reply to Open selects WAV. After Ready, Classic sends each admitted PCM block once.

## Lifetime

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

The five-second budget starts at VAD End. It covers outstanding Open or Feed calls, queued PCM, and End. The four-second End limit leaves one second of headroom for queued work. Use this budget as the failure limit after speech ends. Once a turn has failed or been cancelled, Classic allows up to 500 ms for cleanup on the original connection. The next Open in that dialogue waits for cleanup. The failed request returns without waiting for cleanup.

The transport stays on one connection per turn. A process restart creates a new connection and pending PCM expires with the old turn. Each turn can queue at most 48 PCM blocks. It can hold one block in flight and one for the next RPC. The first block goes out immediately. After that, the host can combine audio already in the queue into blocks of up to 1600 samples. An ACK confirms receipt of samples, while End returns the final transcript.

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
