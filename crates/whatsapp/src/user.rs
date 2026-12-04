//! `message_user` outbound: the WhatsApp channel as an [`agent::UserSink`].

use agent::{Outbound, UserSink};

use crate::channel::Handle;

#[async_trait::async_trait]
impl UserSink for Handle {
    /// `"whatsapp"`: the `via` value and the word in the tool result.
    fn name(&self) -> &'static str {
        "whatsapp"
    }

    async fn deliver(&self, _m: &Outbound, _fallback: bool) -> Result<Option<String>, String> {
        todo!("implemented in user milestone")
    }
}
