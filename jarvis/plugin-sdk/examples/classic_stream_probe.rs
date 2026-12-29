//! Neutral process provider for Classic STT transport tests.
use jarvis_plugin_sdk::{Plugin, Response, Value, json, process, streaming_stt as stt};
use std::{fs::OpenOptions, io::Write, sync::Mutex};

struct Capture {
    offer: stt::Open,
    received: u32,
    checksum: i64,
}

#[derive(Default)]
struct Probe(Mutex<Option<Capture>>);

fn trace(line: &str) -> Result<(), String> {
    let mut out = OpenOptions::new()
        .create(true)
        .append(true)
        .open("stream-probe.log")
        .map_err(|e| e.to_string())?;
    writeln!(out, "{line}").map_err(|e| e.to_string())
}

fn read<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    if !params.is_object() {
        return Err("invalid_request".into());
    }
    serde_json::from_value(params).map_err(|_| "invalid_request".to_string())
}

impl Probe {
    fn capture(&self) -> Result<std::sync::MutexGuard<'_, Option<Capture>>, String> {
        self.0.lock().map_err(|_| "capture_poisoned".into())
    }
}

impl Plugin for Probe {
    fn request(&self, method: &str, params: Value) -> Response<'_> {
        let method = method.to_owned();
        Box::pin(async move {
            if method == stt::CANCEL
                && self
                    .capture()?
                    .as_ref()
                    .is_some_and(|s| s.offer.model == "slow_cancel")
            {
                trace("cancel_wait")?;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            // Keep the provider single-session while a test holds End.
            if method == stt::END
                && self
                    .capture()?
                    .as_ref()
                    .is_some_and(|s| s.offer.model == "hold_end")
            {
                trace("end_wait")?;
                while !std::path::Path::new("release-end").exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    let session = params["session"].as_u64();
                    if self.capture()?.as_ref().map(|s| s.offer.session) != session {
                        return Err("cancelled".into());
                    }
                }
            }
            let mut state = self.capture()?;
            match method.as_str() {
                stt::OPEN => {
                    let offer: stt::Open = read(params)?;
                    if !offer.supported() || offer.model == "unsupported" {
                        return Ok(json!(stt::OpenReply::Unsupported));
                    }
                    let session = offer.session;
                    trace("open_attempt")?;
                    if state.is_some() {
                        return Err("busy".into());
                    }
                    trace(&format!("open {session}"))?;
                    *state = Some(Capture {
                        offer,
                        received: 0,
                        checksum: 0,
                    });
                    Ok(json!(stt::OpenReply::Ready {
                        session,
                        version: stt::VERSION
                    }))
                }
                stt::FEED => {
                    let frame: stt::Audio = read(params)?;
                    let capture = state.as_mut().ok_or("unknown_session")?;
                    let samples = frame.decode(&capture.offer, capture.received)?;
                    if capture.offer.model == "crash" {
                        std::process::exit(1);
                    }
                    capture.received += samples.len() as u32;
                    capture.checksum += samples.into_iter().map(i64::from).sum::<i64>();
                    trace(&format!("feed {} {}", frame.session, capture.received))?;
                    Ok(json!(stt::Ack {
                        session: frame.session,
                        received: capture.received
                    }))
                }
                stt::END => {
                    let end: stt::End = read(params)?;
                    let capture = state.as_ref().ok_or("unknown_session")?;
                    if capture.offer.session != end.session || capture.received != end.samples {
                        return Err("invalid_end".into());
                    }
                    let completed = state.take().ok_or("unknown_session")?;
                    trace(&format!(
                        "end {} {} {}",
                        end.session, end.samples, completed.checksum
                    ))?;
                    Ok(json!(stt::Final {
                        session: end.session,
                        samples: end.samples,
                        text: if completed.offer.model == "empty" {
                            String::new()
                        } else {
                            "neutral transcript".into()
                        }
                    }))
                }
                stt::CANCEL => {
                    let cancel: stt::Cancel = read(params)?;
                    if state
                        .as_ref()
                        .is_some_and(|s| s.offer.session == cancel.session)
                    {
                        state.take();
                        trace(&format!("cancel {}", cancel.session))?;
                    }
                    Ok(Value::Null)
                }
                "stt.transcribe" if params["format"] == "wav" && params["rate"] == 16_000 => {
                    trace("wav")?;
                    Ok(json!({"text":"neutral transcript"}))
                }
                _ => Err("unsupported_method".into()),
            }
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    process::serve_rpc(|_, _| Ok(Box::new(Probe::default()))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_requires_a_named_session() {
        assert!(read::<stt::Cancel>(json!([7])).is_err());
        assert_eq!(
            read::<stt::Cancel>(json!({"session": 7})).unwrap().session,
            7
        );
    }
}
