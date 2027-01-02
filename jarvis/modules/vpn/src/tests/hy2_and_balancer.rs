use super::*;
use crate::hysteria2::{blake2b_256, decode_h3_headers, encode_varint, huffman_encode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use quinn::{
    Endpoint, EndpointConfig, RecvStream, ServerConfig,
    crypto::rustls::QuicServerConfig,
    udp::{RecvMeta, Transmit},
};
use std::{
    fmt,
    io::{self, IoSliceMut},
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
};

fn salamander_xor(psk: &[u8], salt: &[u8; 8], payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(psk.len() + 8);
    buf.extend_from_slice(psk);
    buf.extend_from_slice(salt);
    let key = blake2b_256(&buf);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(salt);
    for (i, b) in payload.iter().enumerate() {
        out.push(b ^ key[i & 31]);
    }
    out
}

struct MockSalamanderSocket {
    io: UdpSocket,
    psk: Vec<u8>,
}

impl fmt::Debug for MockSalamanderSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MockSalamanderSocket")
    }
}

struct MockPoller(Arc<MockSalamanderSocket>);
impl fmt::Debug for MockPoller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MockPoller")
    }
}
impl quinn::UdpPoller for MockPoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.io.poll_send_ready(cx)
    }
}

impl quinn::AsyncUdpSocket for MockSalamanderSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(MockPoller(self))
    }
    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        let mut salt = [0u8; 8];
        getrandom::fill(&mut salt).unwrap();
        let wrapped = salamander_xor(&self.psk, &salt, transmit.contents);
        self.io.try_send_to(&wrapped, transmit.destination)?;
        Ok(())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut scratch = [0u8; 2048];
        let mut rb = tokio::io::ReadBuf::new(&mut scratch);
        match self.io.poll_recv_from(cx, &mut rb) {
            Poll::Ready(Ok(addr)) => {
                let raw = rb.filled();
                if raw.len() <= 8 {
                    return Poll::Pending;
                }
                let salt: [u8; 8] = raw[..8].try_into().unwrap();
                let mut key_in = self.psk.clone();
                key_in.extend_from_slice(&salt);
                let key = blake2b_256(&key_in);
                let payload = &raw[8..];
                for (i, b) in payload.iter().enumerate() {
                    bufs[0][i] = b ^ key[i & 31];
                }
                meta[0] = RecvMeta {
                    addr,
                    len: payload.len(),
                    stride: payload.len(),
                    ecn: None,
                    dst_ip: None,
                };
                Poll::Ready(Ok(1))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => Poll::Pending,
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }
    fn max_transmit_segments(&self) -> usize {
        1
    }
    fn max_receive_segments(&self) -> usize {
        1
    }
}

async fn read_varint(recv: &mut RecvStream) -> u64 {
    let mut b0 = [0u8; 1];
    recv.read_exact(&mut b0).await.unwrap();
    let len = 1usize << (b0[0] >> 6);
    let mut v = (b0[0] & 0x3f) as u64;
    if len > 1 {
        let mut rest = [0u8; 7];
        recv.read_exact(&mut rest[..len - 1]).await.unwrap();
        for &b in &rest[..len - 1] {
            v = (v << 8) | b as u64;
        }
    }
    v
}

async fn spawn_mock_hy2_server(
    expected_auth: &'static str,
    salamander_psk: Option<&'static str>,
) -> (u16, String, tokio::task::JoinHandle<()>) {
    let cert = rcgen::generate_simple_self_signed(vec!["hy2.example.org".into()]).unwrap();
    let cert_der = cert.cert.der().clone();
    let pin = hex::encode(ring::digest::digest(&ring::digest::SHA256, cert_der.as_ref()).as_ref());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert_der], key.into())
    .unwrap();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let server_cfg = ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).unwrap()));

    let bind = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0);
    let endpoint = if let Some(psk) = salamander_psk {
        let std_sock = std::net::UdpSocket::bind(bind).unwrap();
        std_sock.set_nonblocking(true).unwrap();
        let sock = Arc::new(MockSalamanderSocket {
            io: UdpSocket::from_std(std_sock).unwrap(),
            psk: psk.as_bytes().to_vec(),
        });
        Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server_cfg),
            sock,
            quinn::default_runtime().unwrap(),
        )
        .unwrap()
    } else {
        Endpoint::server(server_cfg, bind).unwrap()
    };
    let port = endpoint.local_addr().unwrap().port();

    let handle = tokio::spawn(async move {
        while let Some(incoming) = endpoint.accept().await {
            let conn = match incoming.await {
                Ok(c) => c,
                Err(_) => continue,
            };
            tokio::spawn(async move {
                // Echo UDP datagrams unchanged (same Hysteria2 framing).
                let udp_conn = conn.clone();
                tokio::spawn(async move {
                    while let Ok(dgram) = udp_conn.read_datagram().await {
                        let _ = udp_conn.send_datagram(dgram);
                    }
                });
                // Accept client H3 control uni stream.
                let _uni = tokio::spawn({
                    let conn = conn.clone();
                    async move {
                        while let Ok(mut s) = conn.accept_uni().await {
                            let mut buf = [0u8; 256];
                            while let Ok(Some(_)) = s.read(&mut buf).await {}
                        }
                    }
                });
                // First bidi stream: HTTP/3 POST /auth.
                let Ok((mut auth_send, mut auth_recv)) = conn.accept_bi().await else {
                    return;
                };
                let ftype = read_varint(&mut auth_recv).await;
                assert_eq!(ftype, 0x01);
                let flen = read_varint(&mut auth_recv).await as usize;
                let mut block = vec![0u8; flen];
                auth_recv.read_exact(&mut block).await.unwrap();
                let hdrs = decode_h3_headers(&block).unwrap();
                let get = |k: &str| hdrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
                assert_eq!(get(":method"), Some("POST"));
                assert_eq!(get(":path"), Some("/auth"));
                assert_eq!(get(":authority"), Some("hysteria"));
                let ok_auth = get("hysteria-auth") == Some(expected_auth);
                let status = if ok_auth { b"233" } else { b"404" };
                // Reply using Huffman-encoded values (matching quic-go/http3).
                let mut rblock = vec![0x00, 0x00, 0x5f, 0x09]; // :status name ref (24)
                let s_enc = huffman_encode(status);
                rblock.push(0x80 | s_enc.len() as u8);
                rblock.extend_from_slice(&s_enc);
                let name = b"hysteria-udp";
                rblock.push(0x27);
                rblock.push((name.len() - 7) as u8);
                rblock.extend_from_slice(name);
                let v_enc = huffman_encode(b"true");
                rblock.push(0x80 | v_enc.len() as u8);
                rblock.extend_from_slice(&v_enc);
                let mut frame = Vec::new();
                encode_varint(0x01, &mut frame);
                encode_varint(rblock.len() as u64, &mut frame);
                frame.extend_from_slice(&rblock);
                auth_send.write_all(&frame).await.unwrap();
                let _ = auth_send.finish();
                if !ok_auth {
                    return;
                }
                // Serve TCP proxy streams (0x401).
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    tokio::spawn(async move {
                        let req_id = read_varint(&mut recv).await;
                        assert_eq!(req_id, 0x401);
                        let addr_len = read_varint(&mut recv).await as usize;
                        let mut addr = vec![0u8; addr_len];
                        recv.read_exact(&mut addr).await.unwrap();
                        let pad_len = read_varint(&mut recv).await as usize;
                        let mut pad = vec![0u8; pad_len];
                        recv.read_exact(&mut pad).await.unwrap();
                        // Reply OK (0x00, msg="ok", pad="").
                        send.write_all(&[0x00, 0x02, b'o', b'k', 0x00])
                            .await
                            .unwrap();
                        let addr_str = String::from_utf8_lossy(&addr);
                        if addr_str == "www.gstatic.com:80" {
                            let mut req = [0u8; 256];
                            let _ = recv.read(&mut req).await;
                            send.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                                .await
                                .unwrap();
                        } else {
                            let mut data = [0u8; 4];
                            recv.read_exact(&mut data).await.unwrap();
                            assert_eq!(&data, b"ping");
                            send.write_all(b"pong").await.unwrap();
                        }
                        let _ = send.finish();
                    });
                }
            });
        }
    });
    (port, pin, handle)
}

#[test]
fn parses_hysteria2_and_xhttp_reality_issue5_links() {
    let hy = Config::parse(
        "hy2://secret-pw@hy2.example.org:30443?sni=cover.example.org&obfs=salamander&obfs-password=obfs-secret&pinSHA256=sha256/00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff&mport=20000-30000,40000&downmbps=100#HyNode",
    )
    .unwrap();
    assert_eq!(hy.probe_mode(), "hysteria2");
    assert!(hy.supports_udp());
    assert_eq!(hy.info()["network"], "hysteria2");
    assert_eq!(hy.info()["obfs"], "salamander");
    assert!(!hy.info().to_string().contains("secret-pw"));
    assert!(!hy.info().to_string().contains("obfs-secret"));
    assert!(hy.redacted_secrets().contains(&"secret-pw"));
    assert!(hy.redacted_secrets().contains(&"obfs-secret"));

    // Xray finalmask JSON salamander extraction
    let fm = percent_encoding::utf8_percent_encode(
        r#"{"udp":[{"type":"salamander","settings":{"password":"fm-secret"}}]}"#,
        percent_encoding::NON_ALPHANUMERIC,
    );
    let hy_fm = Config::parse(&format!("hysteria2://pw@hy2.example.org?fm={fm}")).unwrap();
    assert_eq!(hy_fm.port, 443);
    assert_eq!(hy_fm.info()["obfs"], "salamander");
    assert!(hy_fm.redacted_secrets().contains(&"fm-secret"));

    // Issue #5 synthetic shape: XHTTP + REALITY + mode=auto + extra + x_padding_bytes
    let pbk = URL_SAFE_NO_PAD.encode([7u8; 32]);
    let extra = percent_encoding::utf8_percent_encode(
        r#"{"mode":"auto","xPaddingBytes":"100-1000","xmux":{"cMaxReuseTimes":0,"hKeepAlivePeriod":0,"hMaxRequestTimes":"600-900","hMaxReusableSecs":"1800-3000","maxConcurrency":"","maxConnections":"2"}}"#,
        percent_encoding::NON_ALPHANUMERIC,
    );
    let issue5 = format!(
        "vless://00000000-0000-4000-8000-000000000000@[2001:db8:100:200::]:443?encryption=none&extra={extra}&fp=chrome&host=&mode=auto&path=%2Fstatic%2Fpath&pbk={pbk}&security=reality&sid=a1&sni=example.com&spx=%2Fpath1&support-x25519mlkem768=true&type=xhttp&x_padding_bytes=100-1000#Node"
    );
    let cfg = Config::parse(&issue5).unwrap();
    assert_eq!(cfg.info()["network"], "xhttp");
    assert_eq!(cfg.info()["security"], "reality");
    assert_eq!(cfg.info()["mode"], "stream-one");
    assert!(!cfg.supports_udp());
}

#[tokio::test]
async fn hysteria2_loopback_tcp_udp_probe_and_salamander() {
    for psk in [None, Some("sal-secret-key")] {
        let (port, pin, server) = spawn_mock_hy2_server("hy2-test-auth", psk).await;
        let obfs_q = psk
            .map(|p| format!("&obfs=salamander&obfs-password={p}"))
            .unwrap_or_default();
        let link = format!(
            "hysteria2://hy2-test-auth@127.0.0.1:{port}?sni=hy2.example.org&pinSHA256={pin}{obfs_q}#MockHy2"
        );
        let vpn = Vpn::new();
        let state = vpn.request(json!({"link": link})).await.unwrap();
        assert_eq!(state["udp"], true);
        let mut s = socks(&state, "no-local-dns.invalid.xx", 443).await;
        s.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        s.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");
        drop(s);

        // UDP round-trip through Hysteria2 QUIC datagrams.
        let mut ctrl = TcpStream::connect(state["socks"].as_str().unwrap())
            .await
            .unwrap();
        ctrl.write_all(&[5, 2, 0, 2]).await.unwrap();
        let mut resp = [0u8; 2];
        ctrl.read_exact(&mut resp).await.unwrap();
        let u = state["user"].as_str().unwrap().as_bytes();
        let p = state["pass"].as_str().unwrap().as_bytes();
        let mut auth = vec![1, u.len() as u8];
        auth.extend(u);
        auth.push(p.len() as u8);
        auth.extend(p);
        ctrl.write_all(&auth).await.unwrap();
        ctrl.read_exact(&mut resp).await.unwrap();
        ctrl.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        let mut assoc = [0u8; 10];
        ctrl.read_exact(&mut assoc).await.unwrap();
        assert_eq!(assoc[1], 0);
        let relay_port = u16::from_be_bytes([assoc[8], assoc[9]]);
        let client_udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let pkt = [0, 0, 0, 1, 198, 51, 100, 1, 0, 53, b'h', b'i'];
        client_udp
            .send_to(&pkt, (Ipv4Addr::LOCALHOST, relay_port))
            .await
            .unwrap();
        let mut rbuf = [0u8; 64];
        let (n, _) = tokio::time::timeout(std::time::Duration::from_secs(3), client_udp.recv_from(&mut rbuf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&rbuf[..n], &pkt);

        vpn.stop().await;
        server.abort();
    }

    // Separate server for Vpn::probe check.
    let (port, pin, server) = spawn_mock_hy2_server("hy2-probe-auth", None).await;
    let link = format!(
        "hysteria2://hy2-probe-auth@127.0.0.1:{port}?sni=hy2.example.org&pinSHA256={pin}#ProbeHy2"
    );
    let probed = Vpn::probe(json!({"link": link, "timeout_ms": 5000})).await.unwrap();
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["code"], 204);
    assert_eq!(probed["mode"], "hysteria2");
    server.abort();
}

#[tokio::test]
async fn balancer_fails_over_to_healthy_hysteria2_and_probes_alive() {
    // Primary #1 is an unreachable closed local port; primary #2 is live mock Hysteria2.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let (hy_port, pin, server) = spawn_mock_hy2_server("bal-hy2-secret", None).await;
    let dead_vless = format!("vless://{UUID}@127.0.0.1:{dead_port}?type=tcp&security=none#Dead");
    let live_hy2 = format!(
        "hysteria2://bal-hy2-secret@127.0.0.1:{hy_port}?sni=hy2.example.org&pinSHA256={pin}#LiveHy2"
    );
    let bal = json!({
        "type": "balancer",
        "name": "Auto",
        "strategy": "least_load",
        "primary": [dead_vless, live_hy2, "ss://unsupported@example.org:8388"],
        "fallback": []
    })
    .to_string();

    let cfg = Config::parse(&bal).unwrap();
    assert_eq!(cfg.probe_mode(), "balancer");
    assert_eq!(cfg.info()["candidates"], 2);
    assert!(!cfg.info().to_string().contains("bal-hy2-secret"));
    assert!(cfg.redacted_secrets().contains(&"bal-hy2-secret"));

    // Reject nested balancers.
    let nested = json!({"type":"balancer","primary":[bal]}).to_string();
    assert!(Config::parse(&nested).is_err());

    let vpn = Vpn::new();
    let state = vpn.request(json!({"link": bal})).await.unwrap();
    assert_eq!(state["udp"], true);
    let mut s = socks(&state, "no-local-dns.invalid.xx", 443).await;
    s.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"pong");
    vpn.stop().await;

    let probe = Vpn::probe(json!({"link": bal, "timeout_ms": 5000})).await.unwrap();
    assert_eq!(probe["ok"], true, "{probe}");
    assert_eq!(probe["mode"], "balancer");
    assert_eq!(probe["alive"], 1);
    assert_eq!(probe["tested"], 2);
    server.abort();
}
