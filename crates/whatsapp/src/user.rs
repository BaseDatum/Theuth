//! `message_user` outbound: the WhatsApp channel as an [`agent::UserSink`].
//! Text goes through the WhatsApp markdown formatter and chunker with picture
//! fences as PNGs in place, then one attachment message per file.

use agent::{Outbound, UserSink};
use artifact::snapshot::{self, Piece};

use crate::channel::Handle;
use crate::text;

#[async_trait::async_trait]
impl UserSink for Handle {
    /// `"whatsapp"`: the `via` value and the word in the tool result.
    fn name(&self) -> &'static str {
        "whatsapp"
    }

    /// Bound pass: the first session of `m.sessions` with a thread.
    /// Fallback: `whatsapp.owner`, text prefixed with `m.origin` on its own line.
    async fn deliver(&self, m: &Outbound, fallback: bool) -> Result<Option<String>, String> {
        let chan = &self.chan;
        let (to, body) = if fallback {
            let owner = chan.owner();
            if owner.is_empty() {
                return Err("whatsapp: no owner configured".into());
            }
            if !chan.is_linked() {
                return Err("whatsapp: not linked".into());
            }
            let to = chan.lock().threads.recipient(&owner);
            (to, format!("{}\n{}", m.origin, m.text))
        } else {
            let to = {
                let s = chan.lock();
                m.sessions
                    .iter()
                    .find_map(|id| s.threads.recipient_for(*id))
            };
            let Some(to) = to else {
                return Ok(None);
            };
            (to, m.text.clone())
        };
        for piece in snapshot::paint(&chan.rt, &body, snapshot::PHONE_WIDTH, chan.pictures).await {
            let ok = match piece {
                Piece::Text(t) => {
                    let formatted = text::markdown_to_whatsapp(&t);
                    formatted.is_empty() || chan.send_chunks(&to, &formatted).await.is_some()
                }
                Piece::Picture(p) => {
                    chan.send_attachment(
                        &to,
                        &p.png,
                        "image/png",
                        Some(&p.name),
                        p.title.as_deref(),
                    )
                    .await
                }
            };
            if !ok {
                return Err("whatsapp: send failed".into());
            }
        }
        for f in &m.files {
            let bytes = tokio::fs::read(&f.path)
                .await
                .map_err(|e| format!("cannot read {}: {e}", f.path.display()))?;
            if !chan
                .send_attachment(&to, &bytes, &f.mime, Some(&f.name), None)
                .await
            {
                return Err(format!("whatsapp: attachment {} failed", f.name));
            }
        }
        Ok(Some(format!("whatsapp: {}", to.number)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent::OutboundFile;
    use runtime::{Runtime, SessionId};

    use super::*;
    use crate::WhatsAppConfig;
    use crate::channel::{self, Recipient};
    use crate::mock::{MockTransport, RecordedOp};
    use crate::transport::{Jid, MediaKind, WhatsAppTransport};

    const OWNER: &str = "+15550001111";
    const OWNER_PN: &str = "15550001111@s.whatsapp.net";
    const FRIEND: &str = "+15550002222";
    const FRIEND_PN: &str = "15550002222@s.whatsapp.net";
    const BOT_PN: &str = "14092230336@s.whatsapp.net";

    async fn fixture() -> (tempfile::TempDir, MockTransport, Handle) {
        let dir = tempfile::tempdir().unwrap();
        let rt = Runtime::new(figment::Figment::new(), dir.path().to_path_buf());
        let transport =
            MockTransport::new().with_saved_session(Jid::parse(BOT_PN).unwrap());
        transport.connect(&dir.path().join("wa.db")).await.unwrap();
        transport.clear_ops();
        let cfg = WhatsAppConfig {
            owner: OWNER.into(),
            ..WhatsAppConfig::default()
        };
        let handle = channel::unstarted(Arc::new(transport.clone()), cfg, rt);
        (dir, transport, handle)
    }

    fn outbound(sessions: Vec<SessionId>, text: &str, files: Vec<OutboundFile>) -> Outbound {
        Outbound {
            sessions,
            origin: "session deadbeef · untitled".into(),
            text: text.into(),
            files,
        }
    }

    #[tokio::test]
    async fn bound_session_gets_formatted_text_then_one_attachment_per_file() {
        let (dir, transport, handle) = fixture().await;
        let (root, child) = (SessionId::new(), SessionId::new());
        handle
            .chan
            .lock()
            .threads
            .bind(&Recipient::new(FRIEND), root);
        let path = dir.path().join("report.pdf");
        std::fs::write(&path, b"%PDF").unwrap();
        let m = outbound(
            vec![child, root],
            "**done**",
            vec![OutboundFile {
                path,
                name: "report.pdf".into(),
                mime: "application/pdf".into(),
                bytes: 4,
            }],
        );
        let r = handle.deliver(&m, false).await;
        assert_eq!(r, Ok(Some(format!("whatsapp: {FRIEND}"))));
        let ops = transport.ops();
        assert_eq!(ops.len(), 2);
        assert!(matches!(
            &ops[0],
            RecordedOp::SendText { to, text, .. } if to.as_str() == FRIEND_PN && text == "*done*"
        ));
        assert!(matches!(
            &ops[1],
            RecordedOp::SendMedia { to, kind: MediaKind::Document, mime, len: 4, .. }
                if to.as_str() == FRIEND_PN && mime == "application/pdf"
        ));
    }

    #[tokio::test]
    async fn fallback_goes_to_owner_with_origin_line() {
        let (_dir, transport, handle) = fixture().await;
        let m = outbound(vec![SessionId::new()], "hi", Vec::new());
        assert_eq!(handle.deliver(&m, false).await, Ok(None));
        assert!(transport.ops().is_empty());
        let r = handle.deliver(&m, true).await;
        assert_eq!(r, Ok(Some(format!("whatsapp: {OWNER}"))));
        let ops = transport.ops();
        assert_eq!(ops.len(), 1);
        assert!(matches!(
            &ops[0],
            RecordedOp::SendText { to, text, .. }
                if to.as_str() == OWNER_PN && text == "session deadbeef · untitled\nhi"
        ));
    }

    #[tokio::test]
    async fn missing_file_is_an_error_after_text() {
        let (dir, transport, handle) = fixture().await;
        let m = outbound(
            Vec::new(),
            "see file",
            vec![OutboundFile {
                path: dir.path().join("nope.bin"),
                name: "nope.bin".into(),
                mime: "application/octet-stream".into(),
                bytes: 0,
            }],
        );
        let r = handle.deliver(&m, true).await;
        assert!(
            r.as_ref().is_err_and(|e| e.starts_with("cannot read ")),
            "{r:?}"
        );
        assert_eq!(transport.ops().len(), 1);
    }
}
