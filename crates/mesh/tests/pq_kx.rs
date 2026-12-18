//! Phase 0 post-quantum TLS key-exchange tests (design 241).
//!
//! Verifies that the workspace `rustls` pin enables `prefer-post-quantum` so
//! `X25519MLKEM768` leads `aws-lc-rs`'s default key-exchange groups and is
//! actually negotiated on both direct rustls TLS 1.3 links and iroh QUIC links.

use std::io::Cursor;
use std::sync::Arc;

use rustls::NamedGroup;
use rustls::crypto::aws_lc_rs;

#[test]
fn aws_lc_rs_default_provider_prefers_x25519mlkem768() {
    let provider = aws_lc_rs::default_provider();
    assert_eq!(
        provider.kx_groups[0].name(),
        NamedGroup::X25519MLKEM768,
        "expected X25519MLKEM768 first in aws_lc_rs::default_provider().kx_groups"
    );
}

#[test]
fn rustls_loopback_negotiates_hybrid_group() {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .expect("generate P-256 test key");
    let params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).expect("cert params");
    let cert = params.self_signed(&key).expect("self-sign test cert");

    let cert_der = rustls::pki_types::CertificateDer::from(cert.der().to_vec());
    let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
        rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()),
    );

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert_der.clone()).expect("add test root");

    let provider = Arc::new(aws_lc_rs::default_provider());
    let server_cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 server versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .expect("server cert"),
    );
    let client_cfg = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 client versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );

    let server_name = rustls::pki_types::ServerName::try_from("localhost").expect("server name");
    let mut client = rustls::ClientConnection::new(client_cfg, server_name).expect("client conn");
    let mut server = rustls::ServerConnection::new(server_cfg).expect("server conn");

    for _ in 0..32 {
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
        let mut c2s = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut c2s).expect("client write_tls");
        }
        if !c2s.is_empty() {
            let mut cursor = Cursor::new(c2s);
            while (cursor.position() as usize) < cursor.get_ref().len() {
                server.read_tls(&mut cursor).expect("server read_tls");
                server
                    .process_new_packets()
                    .expect("server process_new_packets");
            }
        }
        let mut s2c = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut s2c).expect("server write_tls");
        }
        if !s2c.is_empty() {
            let mut cursor = Cursor::new(s2c);
            while (cursor.position() as usize) < cursor.get_ref().len() {
                client.read_tls(&mut cursor).expect("client read_tls");
                client
                    .process_new_packets()
                    .expect("client process_new_packets");
            }
        }
    }

    assert!(!client.is_handshaking(), "client handshake did not finish");
    assert!(!server.is_handshaking(), "server handshake did not finish");
    assert_eq!(
        client
            .negotiated_key_exchange_group()
            .expect("client negotiated kx group")
            .name(),
        NamedGroup::X25519MLKEM768
    );
    assert_eq!(
        server
            .negotiated_key_exchange_group()
            .expect("server negotiated kx group")
            .name(),
        NamedGroup::X25519MLKEM768
    );
}

#[cfg(not(target_os = "ios"))]
#[tokio::test]
async fn iroh_loopback_negotiates_hybrid_group() {
    use std::net::SocketAddr;

    use iroh::SecretKey;
    use iroh::endpoint::{Endpoint, RelayMode, presets};

    const TEST_ALPN: &[u8] = b"theuth/pq-kx-test/1";

    let server = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .alpns(vec![TEST_ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().expect("loopback addr"))
        .expect("server bind_addr")
        .bind()
        .await
        .expect("bind server endpoint");

    let client = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::generate())
        .relay_mode(RelayMode::Disabled)
        .bind_addr("127.0.0.1:0".parse::<SocketAddr>().expect("loopback addr"))
        .expect("client bind_addr")
        .bind()
        .await
        .expect("bind client endpoint");

    let accepting = server.clone();
    let accepted = tokio::spawn(async move {
        accepting
            .accept()
            .await
            .expect("incoming connection")
            .await
            .expect("accept handshake")
    });

    let client_conn = client
        .connect(server.addr(), TEST_ALPN)
        .await
        .expect("client connect");
    let server_conn = accepted.await.expect("accept task");

    for (side, conn) in [("client", &client_conn), ("server", &server_conn)] {
        let hs = conn
            .handshake_data()
            .unwrap_or_else(|| panic!("{side} missing handshake_data"))
            .downcast::<noq_proto::crypto::rustls::HandshakeData>()
            .unwrap_or_else(|_| {
                panic!("{side} handshake_data is not noq_proto rustls HandshakeData")
            });
        assert_eq!(
            hs.negotiated_key_exchange_group,
            Some(NamedGroup::X25519MLKEM768),
            "{side} negotiated unexpected key exchange group"
        );
    }

    client.close().await;
    server.close().await;
}
