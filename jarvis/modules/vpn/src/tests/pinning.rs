//! pcs и vcn из ссылок Xray (#413) на настоящих сертификатах.
use super::*;
use reality_tls::{
    CertificateError,
    client::danger::ServerCertVerifier,
    pki_types::{CertificateDer, ServerName, UnixTime},
};

fn sha256(der: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, der))
}

// CA и выписанный им сертификат на name.
fn chain(name: &str) -> (CertificateDer<'static>, CertificateDer<'static>) {
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name.push(rcgen::DnType::CommonName, "Test CA");
    let ca = params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(params, ca_key);
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf = rcgen::CertificateParams::new(vec![name.to_string()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    (ca.der().clone(), leaf.der().clone())
}

fn self_signed() -> CertificateDer<'static> {
    rcgen::generate_simple_self_signed(vec!["vpn.example.org".into()])
        .unwrap()
        .cert
        .der()
        .clone()
}

fn verifier(query: &str, roots: Arc<reality_tls::RootCertStore>) -> Arc<dyn ServerCertVerifier> {
    let config = Config::parse(&format!(
        "vless://{UUID}@127.0.0.1:443?security=tls&sni=other.example.org{query}"
    ))
    .unwrap();
    let provider = Arc::new(reality_tls::crypto::ring::default_provider());
    transport::server_verifier(&config, roots, provider).unwrap()
}

fn check(
    verifier: &dyn ServerCertVerifier,
    leaf: &CertificateDer<'_>,
    rest: &[CertificateDer<'_>],
    sni: &str,
) -> Result<(), reality_tls::Error> {
    let name = ServerName::try_from(sni.to_string()).unwrap();
    verifier
        .verify_server_cert(leaf, rest, &name, &[], UnixTime::now())
        .map(|_| ())
}

fn name_mismatch(result: Result<(), reality_tls::Error>) -> bool {
    matches!(
        result,
        Err(reality_tls::Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        ))
    )
}

#[test]
fn parses_pcs_and_vcn_like_xray() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let hash = "ab".repeat(32);
    let colons = hash.to_ascii_uppercase().as_bytes().chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .collect::<Vec<_>>()
        .join(":");
    let config = Config::parse(&format!(
        "vless://{UUID}@example.org:443?security=tls&pcs=%20{colons}%20,,{}&vcn=a.example.org,%20b.example.org,",
        "cd".repeat(32)
    ))
    .unwrap();
    assert_eq!(config.pinned_sha256, vec![[0xab; 32], [0xcd; 32]]);
    assert_eq!(config.verify_names.len(), 2);
    assert_eq!(config.server_name, "example.org");
    let proxy = Config::parse(&format!("https://proxy.lan:443?pcs={hash}&vcn=edge.proxy.lan")).unwrap();
    assert_eq!(proxy.pinned_sha256, vec![[0xab; 32]]);
    assert_eq!(proxy.verify_names.len(), 1);
    let plain = Config::parse(&format!("vless://{UUID}@example.org:443?security=tls")).unwrap();
    assert!(plain.pinned_sha256.is_empty() && plain.verify_names.is_empty());
    // У REALITY своя проверка: pcs и vcn там не читаются.
    let pbk = URL_SAFE_NO_PAD.encode([1u8; 32]);
    let reality = Config::parse(&format!(
        "vless://{UUID}@example.org:443?security=reality&pbk={pbk}&sni=example.org&pcs=zz&vcn=bad%20name"
    ))
    .unwrap();
    assert!(reality.pinned_sha256.is_empty() && reality.verify_names.is_empty());
    for bad in [
        format!("pcs={}", "ab".repeat(31)),
        format!("pcs={}", "ab".repeat(33)),
        format!("pcs={}", "zz".repeat(32)),
        format!("pcs={hash},{}", "ab".repeat(16)),
        "vcn=bad%20name".to_string(),
        "vcn=a%2Fb.example.org".to_string(),
    ] {
        assert!(Config::parse(&format!("vless://{UUID}@example.org:443?security=tls&{bad}")).is_err(), "{bad}");
        assert!(Config::parse(&format!("https://proxy.lan:443?{bad}")).is_err(), "{bad}");
    }
    assert!(Config::parse(&format!("http://proxy.lan:8080?pcs={hash}")).is_err());
}

#[test]
fn pinned_leaf_is_accepted_without_chain_or_name_and_other_pins_are_rejected() {
    let own = self_signed();
    let stranger = self_signed();
    let roots = transport::root_store();
    let pinned = verifier(&format!("&pcs={}", sha256(&own).to_uppercase()), roots.clone());
    assert!(check(&*pinned, &own, &[], "other.example.org").is_ok());
    let wrong = verifier(&format!("&pcs={}", sha256(&stranger)), roots.clone());
    assert!(check(&*wrong, &own, &[], "vpn.example.org").is_err());
    // Закреплённый сертификат не CA: подложить его в хвост цепочки к чужому листу нельзя.
    assert!(check(&*wrong, &own, &[stranger.clone()], "vpn.example.org").is_err());
    // pcs сильнее allowInsecure.
    let wrong_insecure = verifier(&format!("&pcs={}&allowInsecure=1", sha256(&stranger)), roots);
    assert!(check(&*wrong_insecure, &own, &[], "vpn.example.org").is_err());
}

#[test]
fn pinned_ca_limits_the_chain_and_names_replace_sni() {
    let (ca, leaf) = chain("real.example.org");
    let (other_ca, forged) = chain("real.example.org");
    let roots = transport::root_store();
    let by_ca = verifier(&format!("&pcs={}", sha256(&ca)), roots.clone());
    assert!(check(&*by_ca, &leaf, &[ca.clone()], "real.example.org").is_ok());
    assert!(name_mismatch(check(&*by_ca, &leaf, &[ca.clone()], "other.example.org")));
    // Закреплённый CA должен прийти в цепочке.
    assert!(check(&*by_ca, &leaf, &[], "real.example.org").is_err());
    // Лист другого CA рядом с закреплённым CA не проходит.
    assert!(check(&*by_ca, &forged, &[ca.clone()], "real.example.org").is_err());
    let by_ca_and_name = verifier(&format!("&pcs={}&vcn=real.example.org", sha256(&ca)), roots.clone());
    assert!(check(&*by_ca_and_name, &leaf, &[ca.clone()], "other.example.org").is_ok());
    let wrong_ca = verifier(&format!("&pcs={}", sha256(&other_ca)), roots);
    assert!(check(&*wrong_ca, &leaf, &[ca], "real.example.org").is_err());
}

#[test]
fn verify_names_check_the_chain_against_roots_by_any_listed_name() {
    let (ca, leaf) = chain("real.example.org");
    let mut roots = (*transport::root_store()).clone();
    roots.add(ca).unwrap();
    let roots = Arc::new(roots);
    let any = verifier("&vcn=a.example.org,%20real.example.org", roots.clone());
    assert!(check(&*any, &leaf, &[], "other.example.org").is_ok());
    // vcn заменяет SNI при проверке: совпадение с SNI уже не помогает.
    let none = verifier("&vcn=c.example.org", roots);
    assert!(name_mismatch(check(&*none, &leaf, &[], "real.example.org")));
    // vcn проверяет цепочку по обычным корням, allowInsecure этого не отменяет.
    let untrusted = verifier("&vcn=real.example.org&allowInsecure=1", transport::root_store());
    assert!(check(&*untrusted, &leaf, &[], "real.example.org").is_err());
}

#[tokio::test]
async fn tcp_and_vision_connect_by_pinned_self_signed_certificate() {
    tokio::time::timeout(Duration::from_secs(8), async {
        for flow in ["", "&flow=xtls-rprx-vision"] {
            let vision = !flow.is_empty();
            let (acceptor, der) = test_tls_with_cert();
            let stranger = self_signed();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                assert!(acceptor.accept(socket).await.is_err());
                let (socket, _) = listener.accept().await.unwrap();
                let mut io = acceptor.accept(socket).await.unwrap();
                if vision {
                    let mut prefix = [0; 18];
                    io.read_exact(&mut prefix).await.unwrap();
                    assert_eq!(prefix[0], 0);
                } else {
                    mock_vless(io).await;
                }
            });
            let target = protocol::Target {
                address: protocol::Address::Domain(b"no-local-dns.invalid.xx".to_vec()),
                port: 443,
            };
            // Сертификат самоподписанный и выписан не на SNI: пустить может только pcs.
            let link = |pin: &str| {
                format!("vless://{UUID}@127.0.0.1:{port}?security=tls&sni=other.example.org&pcs={pin}{flow}")
            };
            let wrong = Config::parse(&link(&sha256(&stranger))).unwrap();
            let tls = transport::tls_config(&wrong).unwrap();
            assert!(transport::dial(&wrong, tls, &target).await.is_err());
            let right = Config::parse(&link(&sha256(&der))).unwrap();
            let tls = transport::tls_config(&right).unwrap();
            let mut io = transport::dial(&right, tls, &target).await.unwrap();
            if !vision {
                io.write_all(b"ping").await.unwrap();
                io.flush().await.unwrap();
                let mut response = [0; 4];
                io.read_exact(&mut response).await.unwrap();
                assert_eq!(&response, b"pong");
            }
            drop(io);
            server.await.unwrap();
        }
    })
    .await
    .unwrap();
}
