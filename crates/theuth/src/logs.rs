//! Engine log setup: the `EnvFilter` (176 R4) and the slow actor handler warning (176 R3).

use std::time::{Duration, Instant};

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

/// `rust_log` (`RUST_LOG`) behind `ort=warn`: ONNX Runtime's INFO is ~840k lines a day
/// ("Reserving memory in BFCArena", "Falling back to … unpacked compute mode"). A directive
/// replaces an earlier one for the same target, so `RUST_LOG=ort=info` still wins.
pub fn env_filter(rust_log: &str) -> EnvFilter {
    EnvFilter::builder().parse_lossy(format!("ort=warn,{rust_log}"))
}

/// jsonrpsee's own targets: at TRACE it prints every request's params and every response whole
/// (`[Methods::inner_call] Method: …, response: …`), which carries cookie values of
/// `web_profile_pull` / `web_profile_push` and secrets of `answer_secret` (209 §9). Both
/// spellings: the crates log under `jsonrpsee-server` / `-core` / `-client` and some events under
/// their module path.
const JSONRPSEE: [&str; 6] = [
    "jsonrpsee-server=info",
    "jsonrpsee_server=info",
    "jsonrpsee-core=info",
    "jsonrpsee_core=info",
    "jsonrpsee-client=info",
    "jsonrpsee_client_transport=info",
];

/// The HTML parsers' targets: obscura's html5ever logs every text token at DEBUG, so a page that
/// echoes what the user typed into a `browser_show_element` card would put it in the log (209
/// §9). Held at INFO like [`JSONRPSEE`].
const PARSERS: [&str; 3] = [
    "html5ever=info",
    "markup5ever=info",
    "markup5ever_rcdom=info",
];

/// The engine's filter: [`env_filter`], then INFO for everything, iroh's pkarr publisher
/// at ERROR — it warns "Failed to publish to pkarr" every 1–13 s while the DNS relay is
/// unreachable (69 Z) and the endpoint keeps working — and jsonrpsee and the HTML parsers at
/// INFO, so neither a bare `RUST_LOG` level nor a directive naming these targets prints RPC
/// bodies ([`JSONRPSEE`]) or page text ([`PARSERS`]); a longer target such as
/// `jsonrpsee_core::server=trace` still would. Added last, these override `RUST_LOG` for their
/// targets, as before.
pub fn engine_filter(rust_log: &str) -> EnvFilter {
    JSONRPSEE.iter().chain(PARSERS.iter()).fold(
        env_filter(rust_log)
            .add_directive(tracing::Level::INFO.into())
            .add_directive(
                "iroh::address_lookup::pkarr=error"
                    .parse()
                    .expect("static directive"),
            ),
        |f, d| f.add_directive(d.parse().expect("static directive")),
    )
}

/// A handler at least this long holds its actor's mailbox long enough to stall callers.
const SLOW: Duration = Duration::from_secs(1);
/// kameo 0.22's per-message span (`actor/kind.rs`), with `actor.name` and `message`.
const SPAN: &str = "actor.handle_message";

/// WARN `slow handler actor=<name> message=<type> took=<ms>ms` (target `actor`) for every
/// kameo handler that runs ≥ [`SLOW`]. Other spans cost one name compare.
pub struct SlowHandlers;

/// Kept in the span's extensions from open to close.
///
/// Duration is measured from `first_enter` to `last_exit` rather than from `on_new_span` to
/// `on_close`: kameo clones `Span::current()` as `caller_span` into downstream mailboxes, keeping
/// a fast publisher's span (e.g. `MessageBus::Publish`) alive until every subscriber finishes.
/// Using `first_enter..last_exit` captures real async mailbox stalls (including `.await` time)
/// without blaming the publisher for downstream queue/handler latency.
struct Started {
    first_enter: Option<Instant>,
    last_exit: Option<Instant>,
    actor: Name,
    message: Name,
}

/// A field value copied inline: kameo passes `&'static str` type names but `Visit` hands
/// them over as `&str`, and a `String` per message is the allocation this layer avoids.
struct Name {
    buf: [u8; 96],
    len: usize,
}

impl Name {
    const EMPTY: Self = Self {
        buf: [0; 96],
        len: 0,
    };

    fn set(&mut self, s: &str) {
        let n = s.floor_char_boundary(self.buf.len());
        self.buf[..n].copy_from_slice(&s.as_bytes()[..n]);
        self.len = n;
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl Visit for Started {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "actor.name" => self.actor.set(value),
            "message" => self.message.set(value),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for SlowHandlers
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        if attrs.metadata().name() != SPAN {
            return;
        }
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut started = Started {
            first_enter: None,
            last_exit: None,
            actor: Name::EMPTY,
            message: Name::EMPTY,
        };
        attrs.record(&mut started);
        span.extensions_mut().insert(started);
    }

    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        if span.name() != SPAN {
            return;
        }
        if let Some(s) = span.extensions_mut().get_mut::<Started>() {
            s.first_enter.get_or_insert_with(Instant::now);
        }
    }

    fn on_exit(&self, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        if span.name() != SPAN {
            return;
        }
        if let Some(s) = span.extensions_mut().get_mut::<Started>() {
            s.last_exit = Some(Instant::now());
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        if span.name() != SPAN {
            return;
        }
        let Some(s) = span.extensions_mut().remove::<Started>() else {
            return;
        };
        let Some(took) = s
            .first_enter
            .zip(s.last_exit)
            .map(|(start, end)| end.saturating_duration_since(start))
        else {
            return;
        };
        if took >= SLOW {
            tracing::warn!(
                target: "actor",
                "slow handler actor={} message={} took={}ms",
                s.actor.as_str(),
                s.message.as_str(),
                took.as_millis()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::Event;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    /// Every event that reaches the subscriber: `(target, level, message)`.
    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<(String, tracing::Level, String)>>>);

    impl<S: Subscriber> Layer<S> for Seen {
        fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
            struct Msg(String);
            impl Visit for Msg {
                fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) {
                    if f.name() == "message" {
                        self.0 = format!("{v:?}");
                    }
                }
            }
            let mut m = Msg(String::new());
            event.record(&mut m);
            let meta = event.metadata();
            self.0
                .lock()
                .unwrap()
                .push((meta.target().into(), *meta.level(), m.0));
        }
    }

    fn ort_levels(rust_log: &str) -> Vec<tracing::Level> {
        let seen = Seen::default();
        let sub = tracing_subscriber::registry()
            .with(engine_filter(rust_log))
            .with(seen.clone());
        tracing::subscriber::with_default(sub, || {
            tracing::info!(target: "ort::logging", "Reserving memory in BFCArena");
            tracing::warn!(target: "ort::logging", "warned");
        });
        let seen = seen.0.lock().unwrap();
        seen.iter()
            .filter(|(t, ..)| t == "ort::logging")
            .map(|(_, l, _)| *l)
            .collect()
    }

    /// 209 §9: jsonrpsee's TRACE/DEBUG lines (whole requests and responses, cookie values
    /// included) never pass, whatever `RUST_LOG` says; its INFO does.
    #[test]
    fn jsonrpsee_bodies_never_reach_the_log() {
        for rust_log in [
            "",
            "debug",
            "trace",
            "jsonrpsee-server=trace",
            "jsonrpsee_core=trace,jsonrpsee-core=trace",
        ] {
            let seen = Seen::default();
            let sub = tracing_subscriber::registry()
                .with(engine_filter(rust_log))
                .with(seen.clone());
            tracing::subscriber::with_default(sub, || {
                tracing::trace!(target: "jsonrpsee-server", "response: body");
                tracing::debug!(target: "jsonrpsee-server", "request: body");
                tracing::trace!(target: "jsonrpsee-core", "response: body");
                tracing::trace!(target: "jsonrpsee_core::server::rpc_module", "request: body");
                tracing::trace!(target: "jsonrpsee-client", "rx: body");
                tracing::info!(target: "jsonrpsee-server", "listening");
            });
            let seen = seen.0.lock().unwrap();
            let got: Vec<&str> = seen
                .iter()
                .filter(|(t, ..)| t.starts_with("jsonrpsee"))
                .map(|(.., m)| m.as_str())
                .collect();
            assert_eq!(got, ["listening"], "RUST_LOG={rust_log}");
        }
    }

    /// 209 §9: html5ever's per-token DEBUG/TRACE (page text, so a value a page echoes) never
    /// passes for a bare level or a directive naming the crate (a longer target still would, as
    /// for jsonrpsee).
    #[test]
    fn html_parser_tokens_never_reach_the_log() {
        for rust_log in ["", "debug", "trace", "html5ever=trace,markup5ever=debug"] {
            let seen = Seen::default();
            let sub = tracing_subscriber::registry()
                .with(engine_filter(rust_log))
                .with(seen.clone());
            tracing::subscriber::with_default(sub, || {
                tracing::debug!(target: "html5ever::tokenizer", "processing token: page text");
                tracing::trace!(target: "html5ever::tree_builder", "page text");
                tracing::debug!(target: "markup5ever::interface", "page text");
                tracing::info!(target: "html5ever::tokenizer", "kept");
            });
            let seen = seen.0.lock().unwrap();
            let got: Vec<&str> = seen
                .iter()
                .filter(|(t, ..)| t.contains("5ever"))
                .map(|(.., m)| m.as_str())
                .collect();
            assert_eq!(got, ["kept"], "RUST_LOG={rust_log}");
        }
    }

    #[test]
    fn ort_speaks_at_warn_unless_rust_log_names_it() {
        use tracing::Level;
        assert_eq!(ort_levels(""), [Level::WARN]);
        assert_eq!(
            ort_levels("debug"),
            [Level::WARN],
            "a bare level keeps ort quiet"
        );
        assert_eq!(ort_levels("ort=info"), [Level::INFO, Level::WARN]);
        assert_eq!(ort_levels("ort::logging=info"), [Level::INFO, Level::WARN]);
        assert_eq!(ort_levels("ort=error"), Vec::<Level>::new());
    }

    #[test]
    fn a_handler_over_a_second_warns_with_its_actor_and_message() {
        let seen = Seen::default();
        let sub = tracing_subscriber::registry()
            .with(engine_filter(""))
            .with(SlowHandlers)
            .with(seen.clone());
        tracing::subscriber::with_default(sub, || {
            let span = |message: &'static str| {
                tracing::info_span!(
                    "actor.handle_message",
                    actor.name = "agent::supervisor::Agents",
                    actor.id = %7,
                    message = message,
                )
            };
            span("agent::Fast").in_scope(|| {});
            span("agent::ListActivity")
                .in_scope(|| std::thread::sleep(SLOW + Duration::from_millis(20)));
            tracing::info_span!("other", message = "x")
                .in_scope(|| std::thread::sleep(SLOW + Duration::from_millis(20)));
        });
        let seen = seen.0.lock().unwrap();
        let warns: Vec<_> = seen.iter().filter(|(t, ..)| t == "actor").collect();
        assert_eq!(warns.len(), 1, "{seen:?}");
        let (_, level, msg) = warns[0];
        assert_eq!(*level, tracing::Level::WARN);
        assert!(
            msg.starts_with(
                "slow handler actor=agent::supervisor::Agents message=agent::ListActivity took="
            ) && msg.ends_with("ms"),
            "{msg}"
        );
    }

    #[test]
    fn cloned_caller_span_does_not_blame_publisher() {
        let seen = Seen::default();
        let sub = tracing_subscriber::registry()
            .with(engine_filter(""))
            .with(SlowHandlers)
            .with(seen.clone());
        tracing::subscriber::with_default(sub, || {
            let bus_span = tracing::info_span!(
                "actor.handle_message",
                actor.name = "kameo_actors::message_bus::MessageBus",
                actor.id = %1,
                message = "Publish<AgentEvent>",
            );
            // Fast publisher enters, clones its span into a subscriber's queue, and exits.
            let caller_span = bus_span.in_scope(|| tracing::Span::current());
            drop(bus_span);
            // Slow subscriber runs later with `caller_span` as its parent, keeping the
            // publisher's span open until the subscriber drops `caller_span`.
            let sub_span = tracing::info_span!(
                parent: &caller_span,
                "actor.handle_message",
                actor.name = "roster::attention::Attention",
                actor.id = %2,
                message = "agent::AgentEvent",
            );
            sub_span.in_scope(|| std::thread::sleep(SLOW + Duration::from_millis(20)));
            drop(sub_span);
            drop(caller_span);
        });
        let seen = seen.0.lock().unwrap();
        let warns: Vec<_> = seen.iter().filter(|(t, ..)| t == "actor").collect();
        assert_eq!(warns.len(), 1, "{seen:?}");
        assert!(
            warns[0]
                .2
                .starts_with("slow handler actor=roster::attention::Attention message=agent::AgentEvent took="),
            "{:?}",
            warns[0]
        );
    }

    #[test]
    fn names_are_cut_on_a_char_boundary() {
        let mut n = Name::EMPTY;
        n.set(&"é".repeat(60));
        assert_eq!(n.as_str(), "é".repeat(48));
    }
}
