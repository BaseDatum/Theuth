//! Integration tests of `web`, linked as one test binary (design 253 §6, row 1.5): each
//! former `tests/<name>.rs` is the module `<name>` here. Run one with
//! `cargo test -p web --test it -- <name>::`.

mod aggregate;
mod charset;
mod client_wreq;
mod compact;
mod cut;
mod download;
mod engines;
mod fetch_retry;
mod fetch_ssrf;
mod http_request;
mod issue;
mod live;
mod request;
mod sources;
mod url;
