//! Shared test helpers: a counting fixed-token source and a client against a wiremock server.

#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use m365::{GraphClient, Resource, TokenError, TokenSource};

/// Hands out `tok-<n>`, `n` counting up after each invalidation.
#[derive(Default)]
pub struct Tokens {
    pub generation: AtomicUsize,
    pub fetched: AtomicUsize,
    pub invalidated: AtomicUsize,
    pub claims_challenges: AtomicUsize,
}

#[async_trait::async_trait]
impl TokenSource for Tokens {
    async fn token(&self, _: Resource) -> Result<String, TokenError> {
        self.fetched.fetch_add(1, Ordering::SeqCst);
        Ok(format!("tok-{}", self.generation.load(Ordering::SeqCst)))
    }

    fn invalidate(&self, _: Resource) {
        self.invalidated.fetch_add(1, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn invalidate_after_rejection(&self, r: Resource, claims_challenge: bool) {
        if claims_challenge {
            self.claims_challenges.fetch_add(1, Ordering::SeqCst);
        }
        self.invalidate(r);
    }
}

/// A token source that always fails with `NoHost`.
pub struct NoHost;

#[async_trait::async_trait]
impl TokenSource for NoHost {
    async fn token(&self, _: Resource) -> Result<String, TokenError> {
        Err(TokenError::NoHost)
    }

    fn invalidate(&self, _: Resource) {}
}

/// A client whose Graph and Outlook roots are the mock server (`/graph`, `/outlook`).
pub fn client(server: &wiremock::MockServer, tokens: Arc<dyn TokenSource>) -> GraphClient {
    GraphClient::with_base(
        tokens,
        &format!("{}/graph", server.uri()),
        &format!("{}/outlook", server.uri()),
    )
}
