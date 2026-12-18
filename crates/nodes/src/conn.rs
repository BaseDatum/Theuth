//! A device-side conn to one node through the relay (32 §4; the Rust mirror of
//! 31 §7.1's `LinkTransport`): the `/h/<id>` WebSocket, presence, the `IK` /
//! `IKpsk2` initiator handshakes and the record codec both conn modes share.

use std::time::Duration;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use link::conn::{MAX_MSG, PairHello, Reassembler, split};
use link::identity::{Identity, MLDSA65_PK_LEN, MLKEM768_PK_LEN, SUBPROTOCOLS, b64};
use link::initiator;
use link::pairing::Parsed;
use link::uplink::{CLOSE_REFUSED, OP_CLOSE, OP_DATA, OP_PRESENCE, device_frame, parse_device};
use serde::Deserialize;
use snow::{HandshakeState, TransportState};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// WebSocket connect deadline.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// msg1 → msg2 deadline (31 §4.5).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Records queued per direction between the pump and its consumer.
const QUEUE: usize = 256;

/// `IKpsk2` msg2 payload.
#[derive(Clone, Debug, Deserialize)]
pub struct PairAccept {
    /// The node's display name.
    pub name: String,
}

/// `IK` / `IKpsk2` session msg2 payload (`SessionHello`, 241 §4.1, link-3 §3).
#[derive(Clone, Debug, Deserialize)]
pub struct SessionHello {
    /// The node's display name.
    #[serde(default)]
    pub name: String,
    /// The node's version string.
    #[serde(default)]
    pub version: String,
    /// Optional ML-KEM-768 encapsulation key advertised on link-1 for opportunistic upgrade.
    #[serde(default)]
    pub mlkem_pub: Option<String>,
    /// Optional ML-DSA-65 verifying key advertised on link-2/link-1 for opportunistic upgrade.
    #[serde(default)]
    pub mldsa_pub: Option<String>,
    /// Set to `true` on the first v3 session when the responder needs our `DeviceAuth` PK (TOFU).
    #[serde(default)]
    pub need_mldsa_pub: Option<bool>,
}

/// Why a handshake did not produce a transport.
#[derive(Debug, thiserror::Error)]
pub enum HandshakeError {
    /// `PRESENCE 0`: the node is not registered at the relay.
    #[error("node is offline")]
    Offline,
    /// `CLOSE 3` before msg2: unknown device, expired/used pairing, or over limit.
    #[error("refused by the node")]
    Refused,
    /// Socket or Noise failure.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// One `/h/<id>` device socket.
pub struct Socket {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

/// `ws[s]://<relay_host>` for a parsed pairing string.
pub fn relay_url(parsed: &Parsed) -> String {
    let scheme = if parsed.secure { "wss" } else { "ws" };
    format!("{scheme}://{}", parsed.relay_host)
}

/// Connect to `<relay>/h/<b64(harness_pub)>` offering `theuth-link-3, theuth-link-2, theuth-link-1`.
pub async fn open(relay: &str, harness_pub: &[u8; 32]) -> anyhow::Result<Socket> {
    let url = format!("{}/h/{}", relay.trim_end_matches('/'), b64(harness_pub));
    let mut req = url.as_str().into_client_request()?;
    req.headers_mut()
        .insert("Sec-WebSocket-Protocol", SUBPROTOCOLS.parse()?);
    let (ws, _) = tokio::time::timeout(DIAL_TIMEOUT, tokio_tungstenite::connect_async(req))
        .await
        .map_err(|_| anyhow::anyhow!("relay {relay}: connect timed out"))??;
    Ok(Socket { ws })
}

impl Socket {
    /// Next `(op, payload)` frame; `None` on EOF, close or error.
    pub async fn recv(&mut self) -> Option<(u8, Bytes)> {
        loop {
            match self.ws.next().await? {
                Ok(Message::Binary(b)) => {
                    if let Some(f) = parse_device(&b) {
                        return Some(f);
                    }
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    /// One `DATA` frame.
    pub async fn send_data(&mut self, payload: &[u8]) -> anyhow::Result<()> {
        Ok(self.ws.send(device_frame(OP_DATA, payload)).await?)
    }

    /// Close the WebSocket (the relay tells the node `CLOSE 0`).
    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

/// Read until the first `PRESENCE`; `Some(online)`, or `None` when the socket ended first.
pub async fn presence(sock: &mut Socket) -> Option<bool> {
    loop {
        match sock.recv().await? {
            (OP_PRESENCE, p) => return Some(p.first() == Some(&1)),
            (OP_CLOSE, _) => return None,
            _ => {}
        }
    }
}

/// Session initiator with `mode` (32 §4.2, 241 §3.3 B, link-3 §3); the socket must have seen
/// `PRESENCE 1`.
/// - Uses `theuth-link-3` `IKpsk2` + `EngineAuth`/`DeviceAuth` whenever `mldsa_pub` is `Some`
///   (never silently downgrades to v2/v1; fails closed if `mlkem_pub` is missing).
/// - Uses `theuth-link-2` `IKpsk2` when only `mlkem_pub` is `Some`.
/// - Uses link-1 `IK` only when both are `None`.
///
/// Returns the transport and the `SessionHello` JSON.
pub async fn handshake(
    sock: &mut Socket,
    identity: &Identity,
    harness_pub: &[u8; 32],
    mlkem_pub: Option<&[u8; MLKEM768_PK_LEN]>,
    mldsa_pub: Option<&[u8; MLDSA65_PK_LEN]>,
    mode: u8,
) -> Result<(TransportState, Vec<u8>), HandshakeError> {
    match (mlkem_pub, mldsa_pub) {
        (Some(kem), Some(dsa)) => {
            let (hs, msg1) = initiator::session_v3(identity, harness_pub, kem, dsa, mode)?;
            complete_v3_session(sock, hs, &msg1, identity, dsa).await
        }
        (None, Some(_)) => Err(HandshakeError::Other(anyhow::anyhow!(
            "mldsa_pub pinned without mlkem_pub; refusing downgrade"
        ))),
        (Some(kem), None) => {
            let (hs, msg1) = initiator::session_v2(identity, harness_pub, kem, mode)?;
            complete(sock, hs, &msg1).await
        }
        (None, None) => {
            let (hs, msg1) = initiator::session(identity, harness_pub, mode)?;
            complete(sock, hs, &msg1).await
        }
    }
}

/// Pairing initiator from a pairing string (32 §4.1, 241 §3.3 A, link-3 §3): uses
/// `theuth-link-3` when `parsed.mldsa_hash` is present, `theuth-link-2` when `parsed.mlkem_pub`
/// is present, else link-1 `IKpsk2`. Returns `(transport, PairAccept, verified_engine_mldsa_pk)`.
pub async fn pair(
    sock: &mut Socket,
    identity: &Identity,
    parsed: &Parsed,
    hello: &PairHello,
) -> Result<(TransportState, PairAccept, Option<[u8; MLDSA65_PK_LEN]>), HandshakeError> {
    match (parsed.mlkem_pub.as_ref(), parsed.mldsa_hash.as_ref()) {
        (Some(kem), Some(mldsa_hash)) => {
            let (hs, msg1) = initiator::pair_v3(
                identity,
                &parsed.harness_pub,
                kem,
                mldsa_hash,
                &parsed.secret,
                hello,
            )?;
            complete_v3_pair(sock, hs, &msg1, identity, mldsa_hash).await
        }
        (None, Some(_)) => Err(HandshakeError::Other(anyhow::anyhow!(
            "v3 pairing string missing mlkem_pub"
        ))),
        (Some(kem), None) => {
            let (hs, msg1) =
                initiator::pair_v2(identity, &parsed.harness_pub, kem, &parsed.secret, hello)?;
            let (transport, payload) = complete(sock, hs, &msg1).await?;
            let accept = serde_json::from_slice(&payload)
                .map_err(|e| HandshakeError::Other(anyhow::anyhow!("PairAccept: {e}")))?;
            Ok((transport, accept, None))
        }
        (None, None) => {
            let (hs, msg1) = initiator::pair(identity, &parsed.harness_pub, &parsed.secret, hello)?;
            let (transport, payload) = complete(sock, hs, &msg1).await?;
            let accept = serde_json::from_slice(&payload)
                .map_err(|e| HandshakeError::Other(anyhow::anyhow!("PairAccept: {e}")))?;
            Ok((transport, accept, None))
        }
    }
}

async fn recv_handshake_data(
    sock: &mut Socket,
    deadline: tokio::time::Instant,
) -> Result<Bytes, HandshakeError> {
    tokio::time::timeout_at(deadline, async {
        loop {
            match sock.recv().await {
                Some((OP_DATA, p)) => return Ok(p),
                Some((OP_CLOSE, r)) if r.first() == Some(&CLOSE_REFUSED) => {
                    return Err(HandshakeError::Refused);
                }
                Some((OP_CLOSE, r)) => {
                    return Err(anyhow::anyhow!("closed by relay (reason {:?})", r.first()).into());
                }
                Some((OP_PRESENCE, p)) if p.first() != Some(&1) => {
                    return Err(HandshakeError::Offline);
                }
                Some(_) => {}
                None => return Err(anyhow::anyhow!("relay closed the socket").into()),
            }
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("handshake timed out"))?
}

/// Send msg1, read msg2 within [`HANDSHAKE_TIMEOUT`], finish (v1/v2).
async fn complete(
    sock: &mut Socket,
    hs: HandshakeState,
    msg1: &[u8],
) -> Result<(TransportState, Vec<u8>), HandshakeError> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    sock.send_data(msg1).await?;
    let msg2 = recv_handshake_data(sock, deadline).await?;
    Ok(initiator::finish(hs, &msg2)?)
}

/// Complete a `theuth-link-3` session handshake: send msg1, read msg2 + `EngineAuth` (nonce 0),
/// verify responder ML-DSA signature BEFORE sending `DeviceAuth` (nonce 0) or any app bytes.
async fn complete_v3_session(
    sock: &mut Socket,
    hs: HandshakeState,
    msg1: &[u8],
    identity: &Identity,
    pinned_mldsa_pub: &[u8; MLDSA65_PK_LEN],
) -> Result<(TransportState, Vec<u8>), HandshakeError> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    sock.send_data(msg1).await?;
    let msg2 = recv_handshake_data(sock, deadline).await?;
    let (mut transport, hello_bytes, handshake_hash) = initiator::finish_with_hash(hs, &msg2)?;
    let engine_auth_ct = recv_handshake_data(sock, deadline).await?;
    initiator::verify_engine_auth_session(
        &mut transport,
        &engine_auth_ct,
        pinned_mldsa_pub,
        &handshake_hash,
    )?;
    let hello: SessionHello = serde_json::from_slice(&hello_bytes)
        .map_err(|e| HandshakeError::Other(anyhow::anyhow!("SessionHello: {e}")))?;
    let include_pk = hello.need_mldsa_pub == Some(true);
    let dev_auth_ct =
        initiator::write_device_auth(&mut transport, identity, &handshake_hash, include_pk)?;
    sock.send_data(&dev_auth_ct).await?;
    Ok((transport, hello_bytes))
}

/// Complete a `theuth-link-3` pairing handshake: send msg1, read msg2 + `EngineAuth` (`PK_PRESENT=1`),
/// check `SHA-256(pk) == expected_mldsa_hash` and verify responder ML-DSA signature BEFORE sending
/// `DeviceAuth` (`PK_PRESENT=0`) or any app bytes.
async fn complete_v3_pair(
    sock: &mut Socket,
    hs: HandshakeState,
    msg1: &[u8],
    identity: &Identity,
    expected_mldsa_hash: &[u8; 32],
) -> Result<(TransportState, PairAccept, Option<[u8; MLDSA65_PK_LEN]>), HandshakeError> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    sock.send_data(msg1).await?;
    let msg2 = recv_handshake_data(sock, deadline).await?;
    let (mut transport, accept_bytes, handshake_hash) = initiator::finish_with_hash(hs, &msg2)?;
    let accept: PairAccept = serde_json::from_slice(&accept_bytes)
        .map_err(|e| HandshakeError::Other(anyhow::anyhow!("PairAccept: {e}")))?;
    let engine_auth_ct = recv_handshake_data(sock, deadline).await?;
    let engine_mldsa_pk = initiator::verify_engine_auth_pair(
        &mut transport,
        &engine_auth_ct,
        expected_mldsa_hash,
        &handshake_hash,
    )?;
    let dev_auth_ct =
        initiator::write_device_auth(&mut transport, identity, &handshake_hash, false)?;
    sock.send_data(&dev_auth_ct).await?;
    Ok((transport, accept, Some(engine_mldsa_pk)))
}

/// The record codec (31 §4.3): one JSON-RPC message ↔ encrypted `flags ‖ chunk`
/// records, FIN on the last. Socket-free so it is testable against a responder.
pub struct Codec {
    transport: TransportState,
    asm: Reassembler,
    buf: Vec<u8>,
}

impl Codec {
    /// Wrap a finished handshake.
    pub fn new(transport: TransportState) -> Self {
        Self {
            transport,
            asm: Reassembler::default(),
            buf: vec![0u8; MAX_MSG],
        }
    }

    /// Encrypt one message into `DATA` payloads.
    pub fn encode(&mut self, text: &[u8]) -> anyhow::Result<Vec<Vec<u8>>> {
        split(text)
            .map(|rec| {
                let n = self.transport.write_message(&rec, &mut self.buf)?;
                Ok(self.buf[..n].to_vec())
            })
            .collect()
    }

    /// Decrypt one `DATA` payload; `Some` when it completed a message.
    pub fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
        let n = self.transport.read_message(data, &mut self.buf)?;
        Ok(self.asm.push(&self.buf[..n])?)
    }
}

/// A conn after the handshake: the codec over its socket.
pub struct Channel {
    codec: Codec,
    sock: Socket,
}

impl Channel {
    /// Pair the socket with its negotiated transport.
    pub fn new(sock: Socket, transport: TransportState) -> Self {
        Self {
            codec: Codec::new(transport),
            sock,
        }
    }

    /// Encrypt and send one message.
    pub async fn send_message(&mut self, text: &[u8]) -> anyhow::Result<()> {
        for rec in self.codec.encode(text)? {
            self.sock.send_data(&rec).await?;
        }
        Ok(())
    }

    /// Next complete message; `None` when the conn ended.
    pub async fn recv_message(&mut self) -> Option<Vec<u8>> {
        loop {
            match self.sock.recv().await? {
                (OP_DATA, p) => match self.codec.decode(&p) {
                    Ok(Some(msg)) => return Some(msg),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::debug!("node conn: bad record: {e}");
                        return None;
                    }
                },
                (OP_CLOSE, _) => return None,
                _ => {}
            }
        }
    }

    /// Hand the conn to a pump task: messages in via the receiver, out via
    /// the sender. The pump ends (and closes the socket) when the relay
    /// closes, every sender is dropped, or the receiver is dropped.
    pub fn split(
        self,
    ) -> (
        mpsc::Sender<Vec<u8>>,
        mpsc::Receiver<Vec<u8>>,
        JoinHandle<()>,
    ) {
        let (in_tx, in_rx) = mpsc::channel(QUEUE);
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(QUEUE);
        let task = tokio::spawn(async move {
            let mut ch = self;
            'pump: loop {
                tokio::select! {
                    m = out_rx.recv() => match m {
                        Some(text) => {
                            if ch.send_message(&text).await.is_err() {
                                break 'pump;
                            }
                        }
                        None => break 'pump,
                    },
                    m = ch.recv_message() => match m {
                        Some(msg) => {
                            if in_tx.send(msg).await.is_err() {
                                break 'pump;
                            }
                        }
                        None => break 'pump,
                    },
                }
            }
            ch.sock.close().await;
        });
        (out_tx, in_rx, task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link::conn::{Handshake, respond};
    use link::identity::params;

    fn identity() -> Identity {
        let kp = snow::Builder::new(params("IK").unwrap())
            .generate_keypair()
            .unwrap();
        Identity::from_private(kp.private.as_slice().try_into().unwrap())
    }

    /// Initiator mode 1 → `link::conn::respond` as the node; one message each
    /// way, the device→node one spanning two records.
    #[test]
    fn codec_round_trip_with_link_responder() {
        let (h, d) = (identity(), identity());
        let (hs, msg1) = initiator::session(&d, &h.public, 1).unwrap();
        let Some(Handshake::Session {
            mut transport,
            msg2,
            mode,
            ..
        }) = respond(&msg1, &h, "node", |k| k == &d.public, |_| false, |_| None)
        else {
            panic!("expected session");
        };
        assert_eq!(mode, 1);
        let (dev, _) = initiator::finish(hs, &msg2).unwrap();
        let mut codec = Codec::new(dev);

        // device → node: 70 000 bytes → two records, reassembled on the node.
        let big = vec![b'x'; 70_000];
        let recs = codec.encode(&big).unwrap();
        assert_eq!(recs.len(), 2);
        let mut asm = Reassembler::default();
        let mut buf = vec![0u8; MAX_MSG];
        let mut got = None;
        for r in &recs {
            let n = transport.read_message(r, &mut buf).unwrap();
            if let Some(m) = asm.push(&buf[..n]).unwrap() {
                got = Some(m);
            }
        }
        assert_eq!(got.unwrap(), big);

        // node → device
        let reply = br#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let mut out = Vec::new();
        for rec in split(reply) {
            let n = transport.write_message(&rec, &mut buf).unwrap();
            out.push(buf[..n].to_vec());
        }
        assert_eq!(out.len(), 1);
        assert_eq!(codec.decode(&out[0]).unwrap().unwrap(), reply);
    }

    #[test]
    fn v2_codec_and_opportunistic_session_hello_upgrade() {
        let kp_h = snow::Builder::new(params("IK").unwrap())
            .generate_keypair()
            .unwrap();
        let mut seed = [0u8; link::identity::MLKEM768_SEED_LEN];
        rand::fill(&mut seed);
        let h =
            Identity::from_private_and_mlkem(kp_h.private.as_slice().try_into().unwrap(), &seed);
        let d = identity();

        // 1. Link-1 session learns mlkem_pub from SessionHello.
        let (hs, msg1) = initiator::session(&d, &h.public, 0).unwrap();
        let Some(Handshake::Session { msg2, .. }) = respond(
            &msg1,
            &h,
            "pq-node",
            |k| k == &d.public,
            |_| false,
            |_| None,
        ) else {
            panic!("expected link-1 session");
        };
        let (_, hello_bytes) = initiator::finish(hs, &msg2).unwrap();
        let hello: SessionHello = serde_json::from_slice(&hello_bytes).unwrap();
        let learned = link::identity::decode_mlkem_pub(hello.mlkem_pub.as_deref().unwrap())
            .expect("valid advertised mlkem_pub");
        assert_eq!(&learned, h.mlkem_public().unwrap());

        // 2. Subsequent session uses v2 IKpsk2 with the learned key.
        let (hs2, msg1_v2) = initiator::session_v2(&d, &h.public, &learned, 1).unwrap();
        let Some(Handshake::Session {
            mut transport,
            msg2: msg2_v2,
            mode,
            ..
        }) = respond(
            &msg1_v2,
            &h,
            "pq-node",
            |k| k == &d.public,
            |_| false,
            |_| None,
        )
        else {
            panic!("expected v2 session");
        };
        assert_eq!(mode, 1);
        let (dev2, hello2_bytes) = initiator::finish(hs2, &msg2_v2).unwrap();
        let hello2: SessionHello = serde_json::from_slice(&hello2_bytes).unwrap();
        assert!(hello2.mlkem_pub.is_none());

        let mut codec = Codec::new(dev2);
        let msg = br#"{"jsonrpc":"2.0","id":2,"method":"info"}"#;
        let recs = codec.encode(msg).unwrap();
        let mut buf = vec![0u8; MAX_MSG];
        let n = transport.read_message(&recs[0], &mut buf).unwrap();
        assert_eq!(&buf[1..n], msg);
    }

    #[test]
    fn v3_session_and_tofu_upgrade_over_link_responder() {
        use link::conn::{DeviceAuthPolicy, respond_with_policy};
        use link::identity::{
            DEVICE_AUTH_TAG_V3, ENGINE_AUTH_TAG_V3, MLDSA65_SEED_LEN, MLKEM768_SEED_LEN,
            decode_auth_frame, encode_auth_frame, verify_mldsa_tagged,
        };

        let make_id = |mlkem_b: u8, mldsa_b: u8| {
            let kp = snow::Builder::new(params("IK").unwrap())
                .generate_keypair()
                .unwrap();
            Identity::from_private_and_pq(
                kp.private.as_slice().try_into().unwrap(),
                &[mlkem_b; MLKEM768_SEED_LEN],
                &[mldsa_b; MLDSA65_SEED_LEN],
            )
        };
        let h = make_id(0x11, 0x22);
        let d = make_id(0x33, 0x44);

        // 1. Link-2 session learns mldsa_pub from SessionHello.
        let (hs2, msg1_v2) =
            initiator::session_v2(&d, &h.public, h.mlkem_public().unwrap(), 0).unwrap();
        let Some(Handshake::Session {
            msg2: msg2_v2, v3, ..
        }) = respond_with_policy(
            &msg1_v2,
            &h,
            "pq-node",
            |k| {
                (k == &d.public).then_some(DeviceAuthPolicy {
                    v2_confirmed: true,
                    v3_confirmed: false,
                    has_mldsa_pub: false,
                })
            },
            |_| None,
        )
        else {
            panic!("expected link-2 session");
        };
        assert!(!v3);
        let (_, hello2_bytes) = initiator::finish(hs2, &msg2_v2).unwrap();
        let hello2: SessionHello = serde_json::from_slice(&hello2_bytes).unwrap();
        let learned_dsa = link::identity::decode_mldsa_pub(hello2.mldsa_pub.as_deref().unwrap())
            .expect("valid advertised mldsa_pub");
        assert_eq!(&learned_dsa, h.mldsa_public().unwrap());

        // 2. First v3 session: engine lacks device mldsa_pub -> sets need_mldsa_pub = true.
        let (hs3, msg1_v3) =
            initiator::session_v3(&d, &h.public, h.mlkem_public().unwrap(), &learned_dsa, 1)
                .unwrap();
        let Some(Handshake::Session {
            mut transport,
            msg2: msg2_v3,
            mode,
            v3,
            handshake_hash: Some(resp_h),
            need_mldsa_pub,
            ..
        }) = respond_with_policy(
            &msg1_v3,
            &h,
            "pq-node",
            |k| {
                (k == &d.public).then_some(DeviceAuthPolicy {
                    v2_confirmed: true,
                    v3_confirmed: false,
                    has_mldsa_pub: false,
                })
            },
            |_| None,
        )
        else {
            panic!("expected v3 session");
        };
        assert!(v3 && need_mldsa_pub && mode == 1);
        let (mut dev3, hello3_bytes, init_h) = initiator::finish_with_hash(hs3, &msg2_v3).unwrap();
        assert_eq!(resp_h, init_h);
        let hello3: SessionHello = serde_json::from_slice(&hello3_bytes).unwrap();
        assert_eq!(hello3.need_mldsa_pub, Some(true));

        // Responder sends EngineAuth (nonce 0, PK_PRESENT = 0).
        let eng_sig = h
            .mldsa
            .as_ref()
            .unwrap()
            .sign_tagged(ENGINE_AUTH_TAG_V3, &resp_h);
        let eng_pt = encode_auth_frame(None, &eng_sig);
        let mut buf = vec![0u8; MAX_MSG];
        let n = transport.write_message(&eng_pt, &mut buf).unwrap();
        initiator::verify_engine_auth_session(&mut dev3, &buf[..n], &learned_dsa, &init_h).unwrap();

        // Initiator sends DeviceAuth (nonce 0, PK_PRESENT = 1 because need_mldsa_pub == true).
        let dev_auth_ct = initiator::write_device_auth(&mut dev3, &d, &init_h, true).unwrap();
        let n = transport.read_message(&dev_auth_ct, &mut buf).unwrap();
        let (Some(got_dev_pk), dev_sig) = decode_auth_frame(&buf[..n], true).unwrap() else {
            panic!("expected device PK in TOFU DeviceAuth");
        };
        assert_eq!(&got_dev_pk, d.mldsa_public().unwrap());
        assert!(verify_mldsa_tagged(
            &got_dev_pk,
            DEVICE_AUTH_TAG_V3,
            &resp_h,
            &dev_sig
        ));

        // Nonce 1 app traffic succeeds cleanly after auth records.
        let mut codec = Codec::new(dev3);
        let msg = br#"{"jsonrpc":"2.0","id":3,"method":"info"}"#;
        let recs = codec.encode(msg).unwrap();
        let n = transport.read_message(&recs[0], &mut buf).unwrap();
        assert_eq!(&buf[1..n], msg);
    }

    #[test]
    fn relay_url_from_parsed() {
        let key = link::pairing::build("ws://127.0.0.1:8787", &[1; 32], &[2; 32], "n", None);
        let p = link::pairing::parse(&key).unwrap();
        assert_eq!(relay_url(&p), "ws://127.0.0.1:8787");
        let key = link::pairing::build("wss://relay.example", &[1; 32], &[2; 32], "n", None);
        assert_eq!(
            relay_url(&link::pairing::parse(&key).unwrap()),
            "wss://relay.example"
        );
    }
}
