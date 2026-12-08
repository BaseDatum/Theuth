//! Manual smoke binary for pairing and messaging over [`whatsapp::wa_rs::WaRsTransport`].
//!
//! Usage:
//!   cargo run -p whatsapp --example pair -- [recipient-jid-or-phone]
//!
//! Environment variables:
//! - `WHATSAPP_STORE_PATH`: SQLite store path (default: `$HOME/.theuth/whatsapp-spike/wa.db`)
//! - `WHATSAPP_DEVICE_NAME`: companion device name shown on the phone (default: `theuth`)
//! - `WHATSAPP_PAIR_PHONE`: optional international phone number to also request
//!   an 8-character pairing code as an alternative to QR scanning.

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use qrcode::QrCode as QrMatrix;
use qrcode::render::unicode;
use tokio::sync::mpsc;
use whatsapp::wa_rs::WaRsTransport;
use whatsapp::{ChatKind, Jid, LinkState, TransportEvent, WhatsAppTransport};

fn default_store_path() -> PathBuf {
    if let Ok(p) = std::env::var("WHATSAPP_STORE_PATH")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".theuth/whatsapp-spike/wa.db")
}

fn parse_target_arg(arg: &str) -> Result<Jid, whatsapp::TransportError> {
    if arg.contains('@') {
        Jid::parse(arg)
    } else {
        Jid::from_phone(arg)
    }
}

fn render_qr_block_art(payload: &str) -> Option<String> {
    let code = QrMatrix::new(payload.as_bytes()).ok()?;
    Some(
        code.render::<unicode::Dense1x2>()
            .quiet_zone(true)
            .build(),
    )
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let store_path = default_store_path();
    let target_jid = match std::env::args().nth(1) {
        Some(raw) => Some(parse_target_arg(&raw)?),
        None => None,
    };
    let pair_phone = std::env::var("WHATSAPP_PAIR_PHONE")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let device_name = std::env::var("WHATSAPP_DEVICE_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "theuth".to_owned());

    println!("WhatsApp spike store: {}", store_path.display());
    println!("Companion device name: {device_name}");
    if let Some(ref to) = target_jid {
        println!("Stdin lines will be sent to: {to}");
    } else {
        println!("No recipient argv[1] provided — running in receive-only mode.");
    }

    let transport: Arc<dyn WhatsAppTransport> =
        Arc::new(WaRsTransport::with_device_name(device_name));
    let mut events = transport.events();

    transport.connect(&store_path).await?;

    // Optional phone-number pair code alternative.
    if let Some(phone) = pair_phone {
        let t = transport.clone();
        tokio::spawn(async move {
            // Wait briefly for the pairing connection to come up.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if matches!(t.link_state(), LinkState::Pairing) {
                match t.request_pair_code(&phone).await {
                    Ok(pc) => println!(
                        "\nPair code for {phone} (valid ~{}s): {}\nEnter on phone: WhatsApp -> Linked Devices -> Link with phone number\n",
                        pc.timeout_secs, pc.code
                    ),
                    Err(e) => eprintln!("Failed to request pair code: {e}"),
                }
            }
        });
    }

    // Event logger task.
    let ev_task = tokio::spawn(async move {
        while let Some(event) = events.next().await {
            match event {
                TransportEvent::QrCode(qr) => {
                    println!(
                        "\nScan from WhatsApp -> Settings -> Linked Devices (valid {}s):",
                        qr.timeout_secs
                    );
                    if let Some(art) = render_qr_block_art(&qr.code) {
                        println!("{art}");
                    }
                    println!("Raw QR: {}\n", qr.code);
                }
                TransportEvent::PairCode(pc) => {
                    println!(
                        "\nPair code (valid {}s): {}\n",
                        pc.timeout_secs, pc.code
                    );
                }
                TransportEvent::LinkStateChanged { state } => {
                    println!("[state] {state:?}");
                }
                TransportEvent::Message(msg) => {
                    let kind = match msg.chat_kind {
                        ChatKind::Direct => "DM",
                        ChatKind::Group => "GROUP",
                    };
                    let who = msg
                        .push_name
                        .as_deref()
                        .map(|n| format!("{n} <{}>", msg.sender))
                        .unwrap_or_else(|| msg.sender.to_string());
                    let body = msg.text.as_deref().unwrap_or("<no text>");
                    let media_note = msg
                        .media
                        .as_ref()
                        .map(|m| {
                            format!(
                                " [media: {:?} mime={} file={}]",
                                m.kind,
                                m.mime.as_deref().unwrap_or("-"),
                                m.file_name.as_deref().unwrap_or("-")
                            )
                        })
                        .unwrap_or_default();
                    let alt = msg
                        .sender_alt
                        .as_ref()
                        .map(|a| format!(" alt={a}"))
                        .unwrap_or_default();
                    println!(
                        "[{kind}] chat={} from={}{alt} id={} from_me={}: {body}{media_note}",
                        msg.chat, who, msg.id, msg.from_me
                    );
                }
                TransportEvent::Reaction(r) => {
                    let alt = r
                        .sender_alt
                        .as_ref()
                        .map(|a| format!(" alt={a}"))
                        .unwrap_or_default();
                    println!(
                        "[reaction] chat={} from={}{alt} target={} emoji={:?}",
                        r.chat, r.sender, r.target_id, r.emoji
                    );
                }
                TransportEvent::Receipt(r) => {
                    let alt = r
                        .sender_alt
                        .as_ref()
                        .map(|a| format!(" alt={a}"))
                        .unwrap_or_default();
                    println!(
                        "[receipt] chat={} from={}{alt} kind={:?} ids={:?}",
                        r.chat, r.sender, r.kind, r.message_ids
                    );
                }
                TransportEvent::Typing(t) => {
                    println!(
                        "[typing] chat={} sender={:?} state={:?}",
                        t.chat, t.sender, t.state
                    );
                }
                TransportEvent::PairingRefused { reason } => {
                    println!("[pairing_refused] {reason}");
                }
            }
        }
    });

    // Read stdin lines on a dedicated OS thread (workspace tokio omits `io-std`).
    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(text) => {
                    if stdin_tx.send(text).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Stdin sender loop (or wait for Ctrl+C).
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\nShutting down...");
                break;
            }
            line = stdin_rx.recv() => {
                match line {
                    Some(text) => {
                        let trimmed = text.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Some(ref to) = target_jid {
                            match transport.send_text(to, trimmed, None).await {
                                Ok(id) => println!("[sent] to={to} id={id}"),
                                Err(e) => eprintln!("[send error] {e}"),
                            }
                        } else {
                            eprintln!("[stdin ignored] pass a recipient JID as argv[1] to send");
                        }
                    }
                    None => {
                        // EOF on stdin; keep listening until Ctrl+C.
                        let _ = tokio::signal::ctrl_c().await;
                        break;
                    }
                }
            }
        }
    }

    let _ = transport.disconnect().await;
    ev_task.abort();
    Ok(())
}
