use super::*;
use tokio::io::{AsyncReadExt,AsyncWriteExt};

#[test]
fn v3_user_transcripts_keep_boundaries_and_ignore_assistant_and_repeats() {
    let mut input = UserTranscripts::default();
    for part in ["вклю", "чи", " свет"] {
        assert_eq!(input.read("input_transcript.added", &json!({"item":{"text":part}})), Some(UserText::Part(part)));
    }
    let user = json!({"turn":{"role":"user","id":"u","transcript":"Включи свет."}});
    let assistant = json!({"turn":{"role":"assistant","id":"a","transcript":"Включаю."}});
    assert_eq!(input.read("turn.done", &user), Some(UserText::Final("Включи свет.")));
    assert_eq!(input.read("turn.done", &assistant), None);
    assert_eq!(input.read("turn.done", &user), None);
    assert_eq!(input.read("turn.done", &json!({"turn":{"role":"user","transcript":" "}})), None);
    assert_eq!(input.read("turn.done", &json!({"turn":{"role":"user","id":"u2","transcript":"Ещё."}})), Some(UserText::Final("Ещё.")));
}

#[test]
fn legacy_user_transcripts_with_deltas_are_still_finalized_by_added() {
    let mut input = UserTranscripts::default();
    assert_eq!(input.read("session.input_transcript.delta", &json!({"delta":"вклю"})), Some(UserText::Part("вклю")));
    assert_eq!(input.read("session.input_transcript.added", &json!({"item":{"text":"Включи"}})), Some(UserText::Final("Включи")));
}

#[test]
fn only_explicit_plugin_calls_extend_the_brain_timeout() {
    let standard = Duration::from_secs(55);
    let plugin = json!({"plugin_wait": true});
    assert_eq!(brain_timeout(&plugin, false), Duration::from_secs(190));
    assert_eq!(brain_timeout(&plugin, true), standard);
    for params in [json!({}), json!({"plugin_wait": false}), json!({"plugin_wait": "true"})] {
        assert_eq!(brain_timeout(&params, false), standard);
    }
}

#[test]
fn client_delegations_are_consumed_once_across_wire_formats() {
    let mut seen = std::collections::HashSet::new();
    let item = json!({
        "type": "delegation", "target": "client", "id": "d1",
        "content": [{"type":"input_text","text":"Какой "}, {"text":"сегодня день?"}]
    });
    let request = json!({"type":"delegation.created", "item":item});
    assert_eq!(take_delegation(&request, &mut seen), Some(("d1".into(), "Какой сегодня день?".into())));
    let replay = json!({"type":"session.delegation.created", "delegation":item});
    assert_eq!(take_delegation(&replay, &mut seen), None);
    let legacy = json!({"type":"delegation.created", "id":"d2", "content":[{"text":"Вопрос"}]});
    assert_eq!(take_delegation(&legacy, &mut seen), Some(("d2".into(), "Вопрос".into())));
    let wrapped = json!({"type":"session.delegation.created", "delegation":{"id":"d3","content":[{"text":"Ещё"}]}});
    assert_eq!(take_delegation(&wrapped, &mut seen), Some(("d3".into(), "Ещё".into())));
}

#[test]
fn invalid_or_other_delegations_do_not_claim_an_id() {
    let mut seen = std::collections::HashSet::new();
    for item in [
        json!({"id":"d", "target":"server", "content":[{"text":"skip"}]}),
        json!({"id":"d", "type":"message", "content":[{"text":"skip"}]}),
        json!({"id":" ", "content":[{"text":"skip"}]}),
        json!({"id":"d", "content":[{"text":"  "}]}),
        json!({"id":"d", "content":[]}),
    ] {
        assert_eq!(take_delegation(&json!({"type":"delegation.created","item":item}), &mut seen), None);
    }
    assert!(seen.is_empty());
    let valid = json!({"type":"delegation.created", "item":{"id":"d","content":[{"text":"ok"}]}});
    assert_eq!(take_delegation(&valid, &mut seen), Some(("d".into(), "ok".into())));
}

#[test]
fn uses_the_high_quality_bitrate_but_respects_the_remote_limit() {
    assert_eq!(audio_bitrate("m=audio 9 UDP/TLS/RTP/SAVPF 111\na=fmtp:111 useinbandfec=1"), 64_000);
    assert_eq!(audio_bitrate("m=audio 9 UDP/TLS/RTP/SAVPF 111\na=fmtp:111 minptime=10; maxaveragebitrate = 32000\r\n"), 32_000);
    assert_eq!(audio_bitrate("m=video 9 UDP/TLS/RTP/SAVPF 111\na=fmtp:111 maxaveragebitrate=8000"), 64_000);
}
struct PeerHandler{gathered:Arc<tokio::sync::Notify>,channel:tokio::sync::mpsc::Sender<Arc<dyn DataChannel>>,audio:tokio::sync::mpsc::Sender<Vec<u8>>}
#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerHandler{
    async fn on_ice_gathering_state_change(&self,state:RTCIceGatheringState){if state==RTCIceGatheringState::Complete{self.gathered.notify_one();}}
    async fn on_data_channel(&self,channel:Arc<dyn DataChannel>){let _=self.channel.send(channel).await;}
    async fn on_track(&self,track:Arc<dyn TrackRemote>){let tx=self.audio.clone();tokio::spawn(async move{while let Some(event)=track.poll().await{if let TrackRemoteEvent::OnRtpPacket(packet)=event{if tx.send(packet.payload.to_vec()).await.is_err(){break;}}}});}
}
#[tokio::test]
async fn loopback_call_keeps_thread_and_carries_opus_and_delegations(){
    call(json!({}), false).await;
}
#[tokio::test]
async fn rejected_live_11_retries_live_1_with_the_same_voice() {
    call(json!({}), true).await;
}
#[tokio::test]
async fn vpn_call_carries_signaling_ice_dtls_opus_and_delegations(){
    let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let vpn=jarvis_vpn::Vpn::new();
    let network=vpn.request(json!({"link":format!("vless://00112233-4455-6677-8899-aabbccddeeff@{}",listener.local_addr().unwrap())})).await.unwrap();
    let packets=Arc::new(std::sync::atomic::AtomicUsize::new(0));let count=packets.clone();
    let proxy=tokio::spawn(async move{
        let mut tasks=tokio::task::JoinSet::new();
        loop{tokio::select!{
            accepted=listener.accept()=>{let (mut io,_)=accepted.unwrap();let count=count.clone();tasks.spawn(async move{
                let mut prefix=[0;22];io.read_exact(&mut prefix).await.unwrap();assert_eq!(prefix[0],0);assert_eq!(prefix[17],0);
                let port=u16::from_be_bytes([prefix[19],prefix[20]]);
                let ip:std::net::IpAddr=match prefix[21]{1=>{let mut ip=[0;4];io.read_exact(&mut ip).await.unwrap();std::net::Ipv4Addr::from(ip).into()},3=>{let mut ip=[0;16];io.read_exact(&mut ip).await.unwrap();std::net::Ipv6Addr::from(ip).into()},2=>{let len=io.read_u8().await.unwrap() as usize;let mut host=vec![0;len];io.read_exact(&mut host).await.unwrap();String::from_utf8(host).unwrap().parse().unwrap()},_=>panic!("address type")};
                io.write_all(&[0,0]).await.unwrap();
                if prefix[18]==1 {let mut target=tokio::net::TcpStream::connect((ip,port)).await.unwrap();let _=tokio::io::copy_bidirectional(&mut io,&mut target).await;}
                else {assert_eq!(prefix[18],2);let socket=tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();socket.connect((ip,port)).await.unwrap();let (mut read,mut write)=tokio::io::split(io);
                    let send=async{loop{let size=read.read_u16().await? as usize;let mut payload=vec![0;size];read.read_exact(&mut payload).await?;socket.send(&payload).await?;count.fetch_add(1,Ordering::SeqCst);}};
                    let receive=async{let mut payload=[0;65535];loop{let size=socket.recv(&mut payload).await?;write.write_u16(size as u16).await?;write.write_all(&payload[..size]).await?;}};
                    let _:std::io::Result<()>=tokio::select!{result=send=>result,result=receive=>result};
                }
            });},
            _=tasks.join_next(),if !tasks.is_empty()=>{},
        }}
    });
    call(network, false).await;
    assert!(packets.load(Ordering::SeqCst)>5,"ICE, DTLS and RTP must traverse VLESS UDP");
    vpn.stop().await;proxy.abort();let _=proxy.await;
}
// The independent Xray fixture only allows loopback TCP destinations. Its
// self-signed certificate is accepted ONLY by this loopback test; the VPN
// module's separate interop test checks the actual pinned certificate.
#[tokio::test]
async fn xhttp_stream_one_call_carries_signaling_ice_dtls_opus_and_delegations(){
    let Ok(path)=std::env::var("JARVIS_XHTTP_FIXTURE_READY") else {
        eprintln!("JARVIS_XHTTP_FIXTURE_READY unset; skipping independent XHTTP voice fixture");
        return;
    };
    let fixture:Value=serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let port=fixture["vless_port"].as_u64().unwrap() as u16;
    let uuid=fixture["uuid"].as_str().unwrap();
    let vpn=jarvis_vpn::Vpn::new();
    let network=vpn.request(json!({"link":format!("vless://{uuid}@127.0.0.1:{port}?type=xhttp&security=tls&sni=localhost&path=%2Fxhttp-fixture&mode=stream-one&allowInsecure=1")})).await.unwrap();
    assert_eq!(network["udp"],false);
    call(network,false).await;
    vpn.stop().await;
}

async fn call(network:Value, fallback: bool){
    call_mode(network, fallback, false, false).await;
}

#[tokio::test]
async fn dot_connects_attaches_carries_audio_and_stops_without_a_live_call() {
    call_mode(json!({}), false, true, false).await;
}

#[tokio::test]
async fn dot_starts_audio_before_attach_finishes_and_waits_for_attach_before_stop() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let (events, _event_rx) = tokio::sync::mpsc::channel(32);
        let services: Callback = Arc::new(move |method, params| {
            let events = events.clone();
            Box::pin(async move {
                match method.as_str() {
                    "voice.stats" | "accounts.ok" => Ok(Value::Null),
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({
                        "_local_id": "test-account-id",
                        "access": "test-access",
                        "account": "test-account",
                        "refresh": "test-refresh",
                        "expires": super::super::now() + 3600
                    })),
                    "voice.event" => {
                        let _ = events.send(params).await;
                        Ok(json!(true))
                    }
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());
        let provider = Arc::new(provider);

        let (channels, _channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, mut audio_rx) = tokio::sync::mpsc::channel(32);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: "audio/opus".into(),
                    clock_rate: 48000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            RtpCodecKind::Audio,
        ).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_handler(handler)
                .with_runtime(Arc::new(webrtc::runtime::TokioRuntime))
                .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
                .build()
                .await
                .unwrap(),
        );
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();

        let actions = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let actions_srv = actions.clone();
        let attach_seen = Arc::new(tokio::sync::Notify::new());
        let attach_seen_srv = attach_seen.clone();
        let release_attach = Arc::new(tokio::sync::Notify::new());
        let release_attach_srv = release_attach.clone();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:").map(str::trim))
                .unwrap()
                .parse()
                .unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap())
                .await
                .unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(
                format!(
                    "HTTP/1.1 201 Created\r\nLocation: /v1/realtime/calls/rtc_early\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    answer.len(),
                    answer
                ).as_bytes(),
            ).await.unwrap();

            for expected in ["attach", "stop"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut line = Vec::new();
                while !line.ends_with(b"\r\n\r\n") {
                    line.push(socket.read_u8().await.unwrap());
                }
                let req = String::from_utf8(line).unwrap();
                assert!(req.contains(&format!("~testdot/voice/calls/rtc_early/{expected} ")), "unexpected req: {req}");
                actions_srv.lock().unwrap().push(expected);
                if expected == "attach" {
                    attach_seen_srv.notify_one();
                    release_attach_srv.notified().await;
                }
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
        });

        let opened = provider
            .request("voice.dot.open", json!({"id": "local-call", "profile": {"dot_id": "testdot"}}))
            .await
            .unwrap();
        assert_eq!(opened["requested_model"], "chatgpt-dot");
        attach_seen.notified().await;

        provider
            .request("voice.feed", json!({"id": "local-call", "pcm": B64.encode(vec![0; 6400])}))
            .await
            .unwrap();
        let packet = audio_rx.recv().await.unwrap();
        assert_eq!(opus::Decoder::new().unwrap().decode(Some(&packet), false, 5760).unwrap().len(), 960);

        let p_close = provider.clone();
        let closing = tokio::spawn(async move {
            p_close.request("voice.close", json!({"id": "local-call"})).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(*actions.lock().unwrap(), vec!["attach"], "stop must wait for in-flight attach");

        release_attach.notify_one();
        closing.await.unwrap();
        server.await.unwrap();
        assert_eq!(*actions.lock().unwrap(), vec!["attach", "stop"]);
        remote.close().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dot_ordered_drop_and_failed_attach_emit_error_without_early_stop() {
    tokio::time::timeout(Duration::from_secs(15), async {
        // 1. Ordered Drop on dot::Call waits for in-flight attach before firing stop.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let actions = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let actions_srv = actions.clone();
        let attach_seen = Arc::new(tokio::sync::Notify::new());
        let attach_seen_srv = attach_seen.clone();
        let release_attach = Arc::new(tokio::sync::Notify::new());
        let release_attach_srv = release_attach.clone();

        let drop_srv = tokio::spawn(async move {
            for expected in ["attach", "stop"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut line = Vec::new();
                while !line.ends_with(b"\r\n\r\n") {
                    line.push(socket.read_u8().await.unwrap());
                }
                let req = String::from_utf8(line).unwrap();
                assert!(req.contains(&format!("/calls/rtc_drop/{expected} ")), "unexpected req: {req}");
                actions_srv.lock().unwrap().push(expected);
                if expected == "attach" {
                    attach_seen_srv.notify_one();
                    release_attach_srv.notified().await;
                }
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
        });

        let client = reqwest::Client::new();
        let root = format!("http://{addr}/calls");
        let resp = http_response_with_location("/v1/realtime/calls/rtc_drop").await;
        let mut call = dot::Call::bind(&root, &resp, |u| client.post(u)).unwrap();
        call.spawn_attach(|_| async {});
        attach_seen.notified().await;
        drop(call);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(*actions.lock().unwrap(), vec!["attach"], "Drop must wait for attach before stop");
        release_attach.notify_one();
        drop_srv.await.unwrap();
        assert_eq!(*actions.lock().unwrap(), vec!["attach", "stop"]);

        // 2. HTTP 500 on /attach after voice.dot.open emits an error event and closes cleanly.
        let (events, mut event_rx) = tokio::sync::mpsc::channel(32);
        let services: Callback = Arc::new(move |method, params| {
            let events = events.clone();
            Box::pin(async move {
                match method.as_str() {
                    "voice.stats" | "accounts.ok" => Ok(Value::Null),
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({
                        "_local_id": "test-account-id",
                        "access": "test-access",
                        "account": "test-account",
                        "refresh": "test-refresh",
                        "expires": super::super::now() + 3600
                    })),
                    "voice.event" => {
                        let _ = events.send(params).await;
                        Ok(json!(true))
                    }
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());

        let (channels, _channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, _audio_rx) = tokio::sync::mpsc::channel(32);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: "audio/opus".into(),
                    clock_rate: 48000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            RtpCodecKind::Audio,
        ).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_handler(handler)
                .with_runtime(Arc::new(webrtc::runtime::TokioRuntime))
                .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
                .build()
                .await
                .unwrap(),
        );
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();

        let srv = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            let length: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:").map(str::trim))
                .unwrap()
                .parse()
                .unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap())
                .await
                .unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(
                format!(
                    "HTTP/1.1 201 Created\r\nLocation: /v1/realtime/calls/rtc_fail\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    answer.len(),
                    answer
                ).as_bytes(),
            ).await.unwrap();

            let (mut socket, _) = listener.accept().await.unwrap();
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n\r\n") {
                line.push(socket.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(line).unwrap().contains("/rtc_fail/attach "));
            socket.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();

            let (mut socket, _) = listener.accept().await.unwrap();
            let mut line = Vec::new();
            while !line.ends_with(b"\r\n\r\n") {
                line.push(socket.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(line).unwrap().contains("/rtc_fail/stop "));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });

        provider
            .request("voice.dot.open", json!({"id": "local-call", "profile": {"dot_id": "testdot"}}))
            .await
            .unwrap();
        let mut saw_err = false;
        let mut saw_closed = false;
        while let Some(ev) = event_rx.recv().await {
            if ev["kind"] == "error" {
                assert!(ev["value"].as_str().unwrap_or("").contains("500"));
                saw_err = true;
            }
            if ev["kind"] == "closed" {
                saw_closed = true;
                break;
            }
        }
        assert!(saw_err && saw_closed);
        provider.request("voice.close", json!({"id": "local-call"})).await.unwrap();
        srv.await.unwrap();
        remote.close().await.unwrap();
    })
    .await
    .unwrap();
}

async fn http_response_with_location(loc: &str) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let loc = loc.to_string();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        while !buf.ends_with(b"\r\n\r\n") {
            buf.push(s.read_u8().await.unwrap());
        }
        let resp = format!("HTTP/1.1 201 Created\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = s.write_all(resp.as_bytes()).await;
    });
    reqwest::get(format!("http://{addr}/call")).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_voice_reaches_a_tcp_only_peer_with_udp_enabled() {
    // A wildcard bind advertises non-loopback interfaces. Use the same interfaces
    // on both peers to match the local address of the outgoing ICE-TCP stream.
    call_mode(json!({}), false, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forced_tcp_uses_tcp_with_a_peer_that_also_offers_udp() {
    call_mode(json!({"voice_transport": "tcp"}), false, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forced_udp_uses_udp_with_a_peer_that_also_offers_tcp() {
    call_mode(json!({"voice_transport": "udp"}), false, false, false).await;
}

async fn call_mode(network:Value, fallback: bool, dot: bool, remote_tcp: bool){
    tokio::time::timeout(Duration::from_secs(25),async{
        let transport = match network["voice_transport"].as_str() {
            Some("tcp") => Some("tcp"),
            Some("udp") => Some("udp"),
            _ => None,
        };
        let tcp_only = remote_tcp || (network["socks"].is_string() && network["udp"] == false);
        let (events,event_rx)=tokio::sync::mpsc::channel(128);let mut event_rx=event_rx;
        let reports=Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));let stats=reports.clone();
        let services:Callback=Arc::new(move|method,params|{let stats=stats.clone();let events=events.clone();let network=network.clone();Box::pin(async move{match method.as_str(){
            "voice.stats"=>{stats.lock().unwrap().push(params);Ok(Value::Null)},
            "network"=>Ok(network),"auth.get"|"accounts.prepare"=>Ok(json!({"_local_id":"test-account-id","access":"test-access","account":"test-account","refresh":"test-refresh","expires":super::super::now()+3600})),
            "accounts.ok"=>Ok(Value::Null),
            "voice.event"=>{events.send(params).await.map_err(|e|e.to_string())?;Ok(json!(true))},"voice.brain"=>{assert_eq!(params["task"],"test task");Ok(json!("done"))},_=>Err("unexpected service".into()),
        }})});
        let mut provider=ChatGpt::new(services);let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();provider.call_url=format!("http://{}/call",listener.local_addr().unwrap());
        let (channels,mut channel_rx)=tokio::sync::mpsc::channel(1);let (audio,mut audio_rx)=tokio::sync::mpsc::channel(32);
        let gathered=Arc::new(tokio::sync::Notify::new());let handler=Arc::new(PeerHandler{gathered:gathered.clone(),channel:channels,audio});
        let mut media=MediaEngine::default();media.register_codec(RTCRtpCodecParameters{rtp_codec:RTCRtpCodec{mime_type:"audio/opus".into(),clock_rate:48000,channels:2,sdp_fmtp_line:"minptime=10;useinbandfec=1".into(),rtcp_feedback:vec![]},payload_type:111,..Default::default()},RtpCodecKind::Audio).unwrap();
        let remote:Arc<dyn PeerConnection>=Arc::new(PeerConnectionBuilder::new().with_media_engine(media).with_handler(handler).with_runtime(Arc::new(webrtc::runtime::TokioRuntime)).with_udp_addrs(if tcp_only { Vec::<String>::new() } else { vec!["0.0.0.0:0".into()] }).with_tcp_addrs(if remote_tcp || transport.is_some() { vec!["0.0.0.0:0".into()] } else if tcp_only { vec!["127.0.0.1:0".into()] } else { Vec::<String>::new() }).build().await.unwrap());
        let remote_ssrc=0x54455354;
        let remote_codec=RTCRtpCodec{mime_type:"audio/opus".into(),clock_rate:48000,channels:2,sdp_fmtp_line:"minptime=10;useinbandfec=1".into(),rtcp_feedback:vec![]};
        let remote_track=Arc::new(TrackLocalStaticSample::new(Instant::now(),MediaStreamTrack::new("peer".into(),"audio".into(),"peer".into(),RtpCodecKind::Audio,vec![RTCRtpEncodingParameters{rtp_coding_parameters:RTCRtpCodingParameters{ssrc:Some(remote_ssrc),..Default::default()},codec:remote_codec,..Default::default()}])).unwrap());
        remote.add_track(remote_track.clone() as Arc<dyn TrackLocal>).await.unwrap();
        let _guard=Guard(Some(remote.clone()));let pc=remote.clone();
        let server=tokio::spawn(async move{
            let models: &[_] = if fallback { &[LIVE_11, LIVE_1] } else { &[LIVE_11] };
            for &model in models {
            let (mut socket,_)=listener.accept().await.unwrap();let mut request=Vec::new();let mut chunk=[0;4096];
            let header_end=loop{let n=socket.read(&mut chunk).await.unwrap();assert!(n>0);request.extend(&chunk[..n]);if let Some(at)=request.windows(4).position(|v|v==b"\r\n\r\n"){break at+4;}assert!(request.len()<65536);};
            let headers=String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            if dot {
                assert!(headers.starts_with("post /backend-api/tbo/"));
                assert!(headers.contains("~testdot/voice/calls "));
                assert!(!headers.contains("thread-id:"));
            } else {
                assert!(headers.contains("thread-id: test-account-id-thread-stable"));
                assert!(headers.contains("session-id: test-account-id-thread-stable"));
            }
            let length:usize=headers.lines().find_map(|line|line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();while request.len()<header_end+length{let n=socket.read(&mut chunk).await.unwrap();assert!(n>0);request.extend(&chunk[..n]);}
            let body:Value=serde_json::from_slice(&request[header_end..header_end+length]).unwrap();
            assert!(body.get("plugin_wait").is_none());
            assert!(body["session"].get("plugin_wait").is_none());
            if dot {
                assert_eq!(body["instant_connect"], true);
                assert!(body.get("session").is_none());
            } else {
                assert_eq!(body["session"]["delegation"]["type"], "client");
                assert_eq!(body["session"]["instructions"], "You are Jarvis");
                assert_eq!(body["session"]["initial_items"][0]["role"],"developer");
                assert_eq!(body["session"]["initial_items"][0]["content"][0]["text"], "You are Jarvis");
                assert_eq!(body["session"]["model"], model);
                assert_eq!(body["session"]["audio"]["output"]["voice"], "aube");
            }
            if fallback && model == LIVE_11 {
                let rejection = r#"{"error":{"code":"model_not_found","param":"model"}}"#;
                socket.write_all(format!("HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rejection}", rejection.len()).as_bytes()).await.unwrap();
                continue;
            }
            let offer = body["sdp"].as_str().unwrap();
            let (tcp, udp) = candidate_counts(offer);
            match transport {
                Some("tcp") => assert!(tcp > 0 && udp == 0),
                Some("udp") => assert!(udp > 0 && tcp == 0),
                _ => {}
            }
            pc.set_remote_description(RTCSessionDescription::offer(offer.to_string()).unwrap()).await.unwrap();let answer=pc.create_answer(None).await.unwrap();pc.set_local_description(answer).await.unwrap();let _=tokio::time::timeout(Duration::from_secs(3),gathered.notified()).await;let answer=pc.local_description().await.unwrap().sdp;
            if transport.is_some() {
                let (tcp, udp) = candidate_counts(&answer);
                assert!(tcp > 0 && udp > 0);
            }
            let location = if dot { "Location: /v1/realtime/calls/rtc_1\r\n" } else { "" };
            socket.write_all(format!("HTTP/1.1 201 Created\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{}",answer.len(),answer).as_bytes()).await.unwrap();
            }
            if dot {
                for action in ["attach", "stop"] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut line = Vec::new();
                    while !line.ends_with(b"\r\n\r\n") {
                        line.push(socket.read_u8().await.unwrap());
                        assert!(line.len() < 16384);
                    }
                    let line = String::from_utf8(line).unwrap();
                    assert!(line.starts_with("POST /backend-api/tbo/"));
                    assert!(line.contains(&format!("~testdot/voice/calls/rtc_1/{action} ")));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                }
            }
        });
        if dot {
            let opened = provider.request("voice.dot.open", json!({"id":"local-call","profile":{"dot_id":"testdot"}})).await.unwrap();
            assert_eq!(opened["requested_model"], "chatgpt-dot");
            assert!(provider.request("voice.say", json!({"id":"local-call","text":"test"})).await.is_err());
            provider.request("voice.feed",json!({"id":"local-call","pcm":B64.encode(vec![0;6400])})).await.unwrap();
            let packet = audio_rx.recv().await.unwrap();
            assert_eq!(opus::Decoder::new().unwrap().decode(Some(&packet), false, 5760).unwrap().len(), 960);
            let channel = channel_rx.recv().await.unwrap();
            for kind in ["response.created", "response.created", "response.done", "response.done"] {
                channel.send_text(&json!({"type":kind,"response":{"id":"r"}}).to_string()).await.unwrap();
            }
            channel.send_text(r#"{"type":"session.closed"}"#).await.unwrap();
            // Транспорт сохраняет ID и порядок. Дубликаты отсекает ядро.
            for kind in ["response.created", "response.created", "response.done", "response.done"] {
                let event = event_rx.recv().await.unwrap();
                assert_eq!(event["kind"], kind);
                assert_eq!(event["value"], "r");
            }
            assert_eq!(event_rx.recv().await.unwrap()["kind"], "closed");
            provider.request("voice.close",json!({"id":"local-call"})).await.unwrap();
            server.await.unwrap();
            remote.close().await.unwrap();
            return;
        }
        let opened = provider.request("voice.open",json!({"id":"local-call","plugin_wait":true,"profile":{"voice":"aube","thread":"thread-stable"},"instructions":"You are Jarvis"})).await.unwrap();
        assert_eq!(opened["requested_model"], if fallback { LIVE_1 } else { LIVE_11 });
        server.await.unwrap();
        if let Some(transport) = transport {
            let pair = remote.sctp().await.unwrap().transport().ice_transport()
                .get_selected_candidate_pair().await.unwrap().unwrap();
            assert_eq!(pair.remote().protocol.to_string(), transport);
        }
        let channel=channel_rx.recv().await.unwrap();
        let actual = "gpt-live-1.1-codex-test";
        channel.send_text(&json!({"type":"session.started","session":{"model":actual}}).to_string()).await.unwrap();
        channel.send_text(&json!({"type":"session.input_transcript.added","item":{"text":"hello"}}).to_string()).await.unwrap();
        channel.send_text(&json!({"type":"turn.done","turn":{"role":"user","id":"u1","transcript":"Hello!"}}).to_string()).await.unwrap();
        channel.send_text(&json!({"type":"delegation.created","item":{"id":"d1","content":[{"text":"test task"}]}}).to_string()).await.unwrap();
        loop {
            if let Some(DataChannelEvent::OnMessage(message)) = channel.poll().await {
                let result: Value = serde_json::from_slice(&message.data).unwrap();
                if result["type"] == "delegation.context.append" {
                    assert_eq!(result["delegation_item_id"], "d1");
                    assert_eq!(result["channel"], "speakable");
                    assert_eq!(result["content"], json!([{"type":"input_text","text":"done"}]));
                    break;
                }
            }
        }
        let mut confirmed = false;
        let mut heard=false;while let Some(event)=event_rx.recv().await{
            if event["kind"]=="model" { assert_eq!(event["value"], actual); confirmed = true; }
            if event["kind"]=="user" && event["value"]=="hello"{assert!(event.get("final").is_none(), "кусок added без дельт — не итог (#66)");heard=true;break;}
        }assert!(heard && confirmed);
        let final_event = event_rx.recv().await.unwrap();
        assert_eq!(final_event["kind"], "user");
        assert_eq!(final_event["value"], "Hello!");
        assert_eq!(final_event["final"], true);
        provider.request("voice.feed",json!({"id":"local-call","pcm":B64.encode(vec![0;6400])})).await.unwrap();let packet=audio_rx.recv().await.unwrap();assert_eq!(opus::Decoder::new().unwrap().decode(Some(&packet),false,5760).unwrap().len(),960);
        let text="Проверка голоса. ".repeat(40);provider.request("voice.say",json!({"id":"local-call","text":text})).await.unwrap();
        let mut spoken=String::new();while spoken.len()<text.len(){if let Some(DataChannelEvent::OnMessage(message))=channel.poll().await{let event:Value=serde_json::from_slice(&message.data).unwrap();assert_eq!(event["type"],"session.context.append");assert_eq!(event["channel"],"speakable");let part=event["content"][0]["text"].as_str().unwrap();assert!(part.len()<=500);spoken.push_str(part);}}assert_eq!(spoken,text);
        // Incoming RTP must stay close to its source clock, including timer jitter.
        // The old `next = now + duration` accumulated ~1 second of lag in this stream.
        let started=Instant::now();let frames=90;
        let send=async{
            let mut encoder=opus::Encoder::new().unwrap();let mut tick=tokio::time::interval(Duration::from_millis(20));
            for index in 0..frames {
                tick.tick().await;
                if index % 12 == 4 {
                    // Late pairs arrive together on the following ticks.
                    tokio::time::sleep(Duration::from_millis(85)).await;
                }
                let pcm: Vec<i16> = (0..320).map(|sample| {
                    let phase = (index * 320 + sample) as f64 * std::f64::consts::TAU * 220.0 / 16000.0;
                    (phase.sin() * 5000.0) as i16
                }).collect();
                let packet = encoder.encode(&pcm).unwrap();
                remote_track.write_sample(remote_ssrc, 111, &rtc::media::Sample {
                    data: packet.into(), duration: Duration::from_millis(20),
                    ..rtc::media::Sample::new(Instant::now())
                }, &[]).await.unwrap();
            }
        };
        let receive=async {
            let mut received = 0;
            let mut heartbeats = 0;
            while received < frames {
                let event = event_rx.recv().await.unwrap();
                match event["kind"].as_str() {
                    Some("audio") => received += 1,
                    Some("heard") => {
                        if heartbeats == 0 {
                            assert!(received < 5, "The first voiced frame must report activity immediately");
                        }
                        heartbeats += 1;
                    }
                    _ => {}
                }
            }
            assert!((2..=12).contains(&heartbeats), "Unexpected voice activity rate: {heartbeats}");
        };
        tokio::join!(send,receive);
        assert!(started.elapsed()<Duration::from_millis(frames*20+400),"RTP playout drifted: {:?}",started.elapsed());
        provider.request("voice.close",json!({"id":"local-call"})).await.unwrap();
        {let reports=reports.lock().unwrap();let report=reports.iter().rev().find(|r|r["report"]["closed"]==true).expect("final stats");
        assert_eq!(report["id"],"test-account-id");assert_eq!(report["report"]["opened"],true);
        assert!(report["report"]["sent_ms"].as_u64().unwrap()>=20);
        assert_eq!(report["report"]["received_ms"],frames*20);
        assert!(report["report"]["connected_ms"].as_u64().unwrap()>=1500);assert!(!report.to_string().contains("test-access"));}
        assert!(provider.request("voice.feed",json!({"id":"local-call","pcm":""})).await.is_err());remote.close().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn voice_warm_builds_standby_without_socks_traffic_and_open_consumes_it() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let socks_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks_listener.local_addr().unwrap();
        let dummy_services: Callback = Arc::new(|_, _| Box::pin(async { Ok(Value::Null) }));
        let standby = StandbyPeer::build(
            &dummy_services,
            json!({"socks": socks_addr.to_string(), "user": "user", "pass": "pass", "udp": true}),
        ).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(60), socks_listener.accept()).await.is_err());
        standby.close().await;

        let (events, mut event_rx) = tokio::sync::mpsc::channel(32);
        let services: Callback = Arc::new(move |method, params| {
            let events = events.clone();
            Box::pin(async move {
                match method.as_str() {
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({"access":"test-access","account":"test-account","refresh":"test-refresh","expires":super::super::now()+3600})),
                    "accounts.ok" => Ok(Value::Null),
                    "voice.event" => { events.send(params).await.map_err(|e| e.to_string())?; Ok(json!(true)) }
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());

        let (channels, mut channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, _audio_rx) = tokio::sync::mpsc::channel(8);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec { mime_type: "audio/opus".into(), clock_rate: 48000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] },
            payload_type: 111,
            ..Default::default()
        }, RtpCodecKind::Audio).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(PeerConnectionBuilder::new().with_media_engine(media).with_handler(handler).with_runtime(Arc::new(webrtc::runtime::TokioRuntime)).with_udp_addrs(vec!["0.0.0.0:0".into()]).with_tcp_addrs(Vec::<String>::new()).build().await.unwrap());
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();
        let server = tokio::spawn(async move {
            for expect_head in [true, false] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                let header_end = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    request.extend(&chunk[..n]);
                    if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") { break at + 4; }
                };
                let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
                if expect_head {
                    assert!(headers.starts_with("head /call"));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                    continue;
                }
                let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();
                while request.len() < header_end + length {
                    let n = socket.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    request.extend(&chunk[..n]);
                }
                let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
                pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap()).await.unwrap();
                let answer = pc.create_answer(None).await.unwrap();
                pc.set_local_description(answer).await.unwrap();
                let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
                let answer = pc.local_description().await.unwrap().sdp;
                socket.write_all(format!("HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", answer.len(), answer).as_bytes()).await.unwrap();
            }
        });

        provider.request("voice.warm", Value::Null).await.unwrap();
        assert!(provider.has_standby(), "voice.warm must pre-build a standby peer");
        let opened = provider.request("voice.open", json!({"id":"warm-call","profile":{"voice":"cove"},"instructions":"hi"})).await.unwrap();
        assert_eq!(opened["requested_model"], LIVE_11);
        assert!(!provider.has_standby(), "voice.open must consume the standby peer");
        server.await.unwrap();
        let channel = channel_rx.recv().await.unwrap();
        channel.send_text(&json!({"type":"session.started","session":{"model":"gpt-live-1.1-codex"}}).to_string()).await.unwrap();
        while let Some(ev) = event_rx.recv().await {
            if ev["kind"] == "model" { break; }
        }
        provider.shutdown().await;
        remote.close().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn voice_say_waits_for_data_channel_open_after_dtls_connect() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let services: Callback = Arc::new(|method, _params| {
            Box::pin(async move {
                match method.as_str() {
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({"access":"test-access","account":"test-account","refresh":"test-refresh","expires":super::super::now()+3600})),
                    "accounts.ok" => Ok(Value::Null),
                    "voice.event" => Ok(json!(true)),
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());

        let (channels, mut channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, _audio_rx) = tokio::sync::mpsc::channel(8);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec { mime_type: "audio/opus".into(), clock_rate: 48000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] },
            payload_type: 111,
            ..Default::default()
        }, RtpCodecKind::Audio).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(PeerConnectionBuilder::new().with_media_engine(media).with_handler(handler).with_runtime(Arc::new(webrtc::runtime::TokioRuntime)).with_udp_addrs(vec!["0.0.0.0:0".into()]).with_tcp_addrs(Vec::<String>::new()).build().await.unwrap());
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") { break at + 4; }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap()).await.unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(format!("HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", answer.len(), answer).as_bytes()).await.unwrap();
        });

        provider.request("voice.open", json!({"id":"say-race","profile":{"voice":"cove"},"instructions":"hi"})).await.unwrap();
        server.await.unwrap();
        let channel = channel_rx.recv().await.unwrap();
        let say_fut = provider.request("voice.say", json!({"id":"say-race","text":"сразу после dtls"}));
        let send_started = async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            channel.send_text(&json!({"type":"session.started","session":{"model":"gpt-live-1.1-codex"}}).to_string()).await.unwrap();
        };
        let (say_res, ()) = tokio::join!(say_fut, send_started);
        say_res.unwrap();
        loop {
            if let Some(DataChannelEvent::OnMessage(message)) = channel.poll().await {
                let event: Value = serde_json::from_slice(&message.data).unwrap();
                assert_eq!(event["type"], "session.context.append");
                assert_eq!(event["content"][0]["text"], "сразу после dtls");
                break;
            }
        }
        provider.shutdown().await;
        remote.close().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn rtp_playout_recovers_from_150ms_stall_without_dropping_packets() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (events, mut event_rx) = tokio::sync::mpsc::channel(256);
        let services: Callback = Arc::new(move |method, params| {
            let events = events.clone();
            Box::pin(async move {
                match method.as_str() {
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({"access":"test-access","account":"test-account","refresh":"test-refresh","expires":super::super::now()+3600})),
                    "accounts.ok" => Ok(Value::Null),
                    "voice.event" => { events.send(params).await.map_err(|e| e.to_string())?; Ok(json!(true)) }
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());

        let (channels, mut channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, _audio_rx) = tokio::sync::mpsc::channel(8);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec { mime_type: "audio/opus".into(), clock_rate: 48000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] },
            payload_type: 111,
            ..Default::default()
        }, RtpCodecKind::Audio).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_handler(handler)
                .with_runtime(Arc::new(webrtc::runtime::TokioRuntime))
                .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
                .with_tcp_addrs(Vec::<String>::new())
                .build()
                .await
                .unwrap(),
        );
        let remote_ssrc = 0x54455355;
        let remote_codec = RTCRtpCodec { mime_type: "audio/opus".into(), clock_rate: 48000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] };
        let remote_track = Arc::new(TrackLocalStaticSample::new(
            Instant::now(),
            MediaStreamTrack::new("peer".into(), "audio".into(), "peer".into(), RtpCodecKind::Audio, vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters { ssrc: Some(remote_ssrc), ..Default::default() },
                codec: remote_codec,
                ..Default::default()
            }]),
        ).unwrap());
        remote.add_track(remote_track.clone() as Arc<dyn TrackLocal>).await.unwrap();
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") { break at + 4; }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap()).await.unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(format!("HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", answer.len(), answer).as_bytes()).await.unwrap();
        });

        provider.request("voice.open", json!({"id":"stall-call","profile":{"voice":"cove"},"instructions":"hi"})).await.unwrap();
        server.await.unwrap();
        let _channel = channel_rx.recv().await.unwrap();

        let frames = 60usize;
        let started = Instant::now();
        let send = async {
            let mut encoder = opus::Encoder::new().unwrap();
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            for index in 0..frames {
                tick.tick().await;
                if index == 20 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                let pcm: Vec<i16> = (0..320).map(|sample| {
                    let phase = (index * 320 + sample) as f64 * std::f64::consts::TAU * 220.0 / 16000.0;
                    (phase.sin() * 5000.0) as i16
                }).collect();
                let packet = encoder.encode(&pcm).unwrap();
                remote_track.write_sample(remote_ssrc, 111, &rtc::media::Sample {
                    data: packet.into(),
                    duration: Duration::from_millis(20),
                    ..rtc::media::Sample::new(Instant::now())
                }, &[]).await.unwrap();
            }
        };
        let receive = async {
            let mut received = 0usize;
            while received < frames {
                let event = event_rx.recv().await.unwrap();
                if event["kind"].as_str() == Some("audio") {
                    received += 1;
                }
            }
            received
        };
        let (_, received) = tokio::join!(send, receive);
        assert_eq!(received, frames);
        assert!(started.elapsed() < Duration::from_millis(frames as u64 * 20 + 600), "stalled playout drifted: {:?}", started.elapsed());
        provider.shutdown().await;
        remote.close().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn voice_transcribe_streams_ogg_opus_and_returns_input_transcript() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let services: Callback = Arc::new(|method, _params| {
            Box::pin(async move {
                match method.as_str() {
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({"access":"test-access","account":"test-account","refresh":"test-refresh","expires":super::super::now()+3600})),
                    "accounts.ok" => Ok(Value::Null),
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());

        let (channels, mut channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, mut audio_rx) = tokio::sync::mpsc::channel(32);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec { mime_type: "audio/opus".into(), clock_rate: 48000, channels: 2, sdp_fmtp_line: "minptime=10;useinbandfec=1".into(), rtcp_feedback: vec![] },
            payload_type: 111,
            ..Default::default()
        }, RtpCodecKind::Audio).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_handler(handler)
                .with_runtime(Arc::new(webrtc::runtime::TokioRuntime))
                .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
                .with_tcp_addrs(Vec::<String>::new())
                .build()
                .await
                .unwrap(),
        );
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") { break at + 4; }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap()).await.unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(format!("HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", answer.len(), answer).as_bytes()).await.unwrap();
        });

        let ogg = crate::ogg::tests::make_test_ogg(15);
        let peer_responder = tokio::spawn(async move {
            let channel = channel_rx.recv().await.unwrap();
            for _ in 0..20 {
                assert!(audio_rx.recv().await.is_some());
            }
            for part in ["вклю", "чи свет", " в спальне"] {
                channel.send_text(&json!({"type":"input_transcript.added","item":{"text":part}}).to_string()).await.unwrap();
            }
            channel.send_text(&json!({"type":"session.output_transcript.delta","delta":"ок"}).to_string()).await.unwrap();
            channel.send_text(&json!({"type":"turn.done","turn":{"role":"user","id":"u1","transcript":"Включи свет в спальне."}}).to_string()).await.unwrap();
            channel.send_text(&json!({"type":"turn.done","turn":{"role":"assistant","id":"a1","transcript":"Ок."}}).to_string()).await.unwrap();
            channel
        });

        let res = provider
            .request("voice.transcribe", json!({"audio": B64.encode(ogg), "format": "ogg", "language": "ru", "voice": "cove"}))
            .await
            .unwrap();
        assert_eq!(res["text"], "Включи свет в спальне.");
        server.await.unwrap();
        let _ch = peer_responder.await.unwrap();
        provider.shutdown().await;
        remote.close().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn dot_call_uses_tbo_owner_account_and_codex_headers() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tbo_owner = "f32ca0b6f320554905a1d07513172daf999ce70a9f116dd7c7a8ff3c82d7dfca";
        let tbo_dot = "6b10f0a15ec0819fa0245ec15fbc0898";
        let full_dot_id = format!("{tbo_owner}~{tbo_dot}");

        let (events, _event_rx) = tokio::sync::mpsc::channel(32);
        let services: Callback = Arc::new(move |method, params| {
            let events = events.clone();
            Box::pin(async move {
                match method.as_str() {
                    "voice.stats" | "accounts.ok" => Ok(Value::Null),
                    "network" => Ok(json!({})),
                    "auth.get" | "accounts.prepare" => Ok(json!({
                        "_local_id": "test-account-id",
                        "access": "test-access",
                        "account": "jwt-account-uuid-1",
                        "refresh": "test-refresh",
                        "expires": super::super::now() + 3600
                    })),
                    "voice.event" => {
                        let _ = events.send(params).await;
                        Ok(json!(true))
                    }
                    _ => Err("unexpected service".into()),
                }
            })
        });
        let mut provider = ChatGpt::new(services);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        provider.call_url = format!("http://{}/call", listener.local_addr().unwrap());
        let provider = Arc::new(provider);

        let (channels, _channel_rx) = tokio::sync::mpsc::channel(1);
        let (audio, _audio_rx) = tokio::sync::mpsc::channel(32);
        let gathered = Arc::new(tokio::sync::Notify::new());
        let handler = Arc::new(PeerHandler { gathered: gathered.clone(), channel: channels, audio });
        let mut media = MediaEngine::default();
        media.register_codec(
            RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: "audio/opus".into(),
                    clock_rate: 48000,
                    channels: 2,
                    sdp_fmtp_line: "minptime=10;useinbandfec=1".into(),
                    rtcp_feedback: vec![],
                },
                payload_type: 111,
                ..Default::default()
            },
            RtpCodecKind::Audio,
        ).unwrap();
        let remote: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_media_engine(media)
                .with_handler(handler)
                .with_runtime(Arc::new(webrtc::runtime::TokioRuntime))
                .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
                .build()
                .await
                .unwrap(),
        );
        let _guard = Guard(Some(remote.clone()));
        let pc = remote.clone();

        let captured_headers = Arc::new(Mutex::new(Vec::<String>::new()));
        let cap_srv = captured_headers.clone();
        let expected_owner = tbo_owner.to_string();
        let expected_dot = full_dot_id.clone();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                request.extend(&chunk[..n]);
                if let Some(at) = request.windows(4).position(|v| v == b"\r\n\r\n") { break at + 4; }
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_lowercase();
            assert!(headers.contains(&format!("post /backend-api/tbo/{expected_dot}/voice/calls ")), "{headers}");
            cap_srv.lock().unwrap().push(headers.clone());
            let length: usize = headers.lines().find_map(|line| line.strip_prefix("content-length:").map(str::trim)).unwrap().parse().unwrap();
            while request.len() < header_end + length {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend(&chunk[..n]);
            }
            let body: Value = serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
            pc.set_remote_description(RTCSessionDescription::offer(body["sdp"].as_str().unwrap().to_string()).unwrap()).await.unwrap();
            let answer = pc.create_answer(None).await.unwrap();
            pc.set_local_description(answer).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(3), gathered.notified()).await;
            let answer = pc.local_description().await.unwrap().sdp;
            socket.write_all(
                format!(
                    "HTTP/1.1 201 Created\r\nLocation: /backend-api/tbo/{expected_dot}/voice/calls/rtc_tbo\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    answer.len(),
                    answer
                ).as_bytes(),
            ).await.unwrap();

            for expected in ["attach", "stop"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut line = Vec::new();
                while !line.ends_with(b"\r\n\r\n") {
                    line.push(socket.read_u8().await.unwrap());
                }
                let req = String::from_utf8(line).unwrap().to_lowercase();
                assert!(req.contains(&format!("/backend-api/tbo/{expected_dot}/voice/calls/rtc_tbo/{expected} ")), "{req}");
                cap_srv.lock().unwrap().push(req);
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
            let _ = expected_owner;
        });

        let opened = provider
            .request("voice.dot.open", json!({"id": "local-call", "profile": {"dot_id": full_dot_id}}))
            .await
            .unwrap();
        assert_eq!(opened["requested_model"], "chatgpt-dot");
        provider.request("voice.close", json!({"id": "local-call"})).await.unwrap();
        server.await.unwrap();

        let headers_list = captured_headers.lock().unwrap();
        assert_eq!(headers_list.len(), 3);
        for hdr in headers_list.iter() {
            assert!(hdr.contains(&format!("chatgpt-account-id: {tbo_owner}")), "missing owner account header: {hdr}");
            assert!(!hdr.contains("jwt-account-uuid-1"), "must not leak JWT account header: {hdr}");
            assert!(hdr.contains("originator: codex browser"), "missing Originator header: {hdr}");
            assert!(hdr.contains("x-openai-web-frontend: codex_webview"), "missing X-Openai-Web-Frontend header: {hdr}");
        }

        provider.shutdown().await;
        remote.close().await.unwrap();
    }).await.unwrap();
}

mod interruption {
    use super::super::*;

    #[test]
    fn fence_includes_packets_after_a_loss_and_wraps() {
        let packets = BTreeMap::from([(65534, vec![]), (0, vec![]), (1, vec![])]);
        assert_eq!(after_interrupt(None, &packets), None);
        assert_eq!(after_interrupt(Some(65534), &packets), Some(2));
        assert_eq!(after_interrupt(Some(9), &BTreeMap::new()), Some(9));
        assert_eq!(after_interrupt(Some(65535), &BTreeMap::from([(65535, vec![])])), Some(0));
    }

    #[tokio::test]
    async fn interruption_orders_inflight_pcm_before_clear_and_discards_queued_epoch() {
        let playout = Arc::new(AudioOrder::new());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let first = Arc::new(AtomicBool::new(true));
        let services: Callback = {
            let events = events.clone(); let entered = entered.clone();
            let release = release.clone();
            Arc::new(move |_, params| {
                let events = events.clone(); let entered = entered.clone();
                let release = release.clone(); let first = first.clone();
                Box::pin(async move {
                    if params["kind"] == "audio" && first.swap(false, Ordering::SeqCst) {
                        entered.notify_one();
                        release.notified().await;
                    }
                    events.lock().unwrap().push(params);
                    Ok(Value::Null)
                })
            })
        };
        let (_stop, stop) = tokio::sync::watch::channel(false);
        let (audio, receiver) = tokio::sync::mpsc::channel(16);
        audio.send((0, vec![1000])).await.unwrap();
        audio.send((0, vec![2000])).await.unwrap();
        let forward = tokio::spawn(forward_audio(services.clone(), "call".into(), stop, playout.clone(), receiver));
        entered.notified().await;
        let interruption = playout.interrupt(&services, "call");
        tokio::pin!(interruption);
        // Poll once to enqueue the delivery lock behind the in-flight callback.
        tokio::select! {
            biased;
            _ = &mut interruption => panic!("in-flight PCM must finish first"),
            _ = std::future::ready(()) => {}
        }
        release.notify_one();
        interruption.await;
        audio.send((1, vec![3000])).await.unwrap();
        drop(audio);
        forward.await.unwrap();
        let events = events.lock().unwrap();
        let delivered: Vec<_> = events.iter().filter(|event| event["kind"] != "heard").collect();
        assert_eq!(delivered.len(), 3);
        assert_eq!(delivered[0]["value"], B64.encode(1000i16.to_le_bytes()));
        assert_eq!(delivered[1]["kind"], "speech_started");
        assert_eq!(delivered[2]["value"], B64.encode(3000i16.to_le_bytes()));
    }

    #[tokio::test]
    async fn first_user_turn_and_repeated_interruptions_keep_the_next_reply() {
        let playout = Arc::new(AudioOrder::new());
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let services: Callback = {
            let events = events.clone();
            Arc::new(move |_, params| {
                let events = events.clone();
                Box::pin(async move { events.lock().unwrap().push(params); Ok(Value::Null) })
            })
        };
        playout.interrupt(&services, "call").await;
        playout.interrupt(&services, "call").await;
        let (_stop, stop) = tokio::sync::watch::channel(false);
        let (audio, receiver) = tokio::sync::mpsc::channel(16);
        for _ in 0..16 { audio.send((1, vec![2000])).await.unwrap(); }
        let forward = tokio::spawn(forward_audio(services, "call".into(), stop, playout, receiver));
        audio.send((2, vec![3000])).await.unwrap();
        drop(audio);
        forward.await.unwrap();
        let events = events.lock().unwrap();
        let audio: Vec<_> = events.iter().filter(|event| event["kind"] == "audio").collect();
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0]["value"], B64.encode(3000i16.to_le_bytes()));
    }
}
