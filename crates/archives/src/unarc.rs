//! 7z, RAR, LHA/LZH, ARJ and CAB through `unarc-rs`'s unified reader.

use std::io::{self, Write};

use unarc_rs::unified::{ArchiveEntryKind, ArchiveFormat, ArchiveOptions};

use crate::{Entry, EntryKind, Kind, Limits, ReadSeek, Step, Visitor};

fn format(kind: Kind) -> ArchiveFormat {
    match kind {
        Kind::SevenZ => ArchiveFormat::SevenZ,
        Kind::Rar => ArchiveFormat::Rar,
        Kind::Lzh => ArchiveFormat::Lha,
        Kind::Arj => ArchiveFormat::Arj,
        _ => ArchiveFormat::Cab,
    }
}

/// `unarc-rs` reports a missing password in several error shapes; all of them mean "encrypted".
fn is_password_error(e: &unarc_rs::error::ArchiveError) -> bool {
    use unarc_rs::error::ArchiveError as E;
    matches!(
        e,
        E::PasswordRequired { .. } | E::EncryptionRequired { .. } | E::InvalidPassword { .. }
    )
}

fn err(kind: Kind, e: unarc_rs::error::ArchiveError) -> anyhow::Error {
    if is_password_error(&e) {
        anyhow::anyhow!("{}: encrypted archive; no password was given", kind.name())
    } else {
        anyhow::anyhow!("{}: {e}", kind.name())
    }
}

pub(crate) fn walk(
    src: &mut dyn ReadSeek,
    kind: Kind,
    limits: &Limits,
    v: &mut dyn Visitor,
) -> anyhow::Result<()> {
    let opts = ArchiveOptions::new()
        .with_max_entry_size(Some(limits.max_unpacked))
        .with_max_total_size(Some(limits.max_unpacked));
    let mut arc = format(kind)
        .open_with_options(src, opts)
        .map_err(|e| err(kind, e))?;
    while let Some(ue) = arc.next_entry().map_err(|e| err(kind, e))? {
        limits.check()?;
        let ekind = match ue.kind() {
            ArchiveEntryKind::File => EntryKind::File,
            ArchiveEntryKind::Directory => EntryKind::Dir,
            ArchiveEntryKind::SymbolicLink => EntryKind::Symlink,
            ArchiveEntryKind::HardLink => EntryKind::Hardlink,
            _ => EntryKind::Other,
        };
        let mtime = ue.modified_time().and_then(|d| {
            crate::zipr::chrono_free_unix(
                d.year(),
                d.month(),
                d.day(),
                d.hour(),
                d.minute(),
                d.second(),
            )
        });
        let e = Entry {
            path: ue.name().replace('\\', "/"),
            size: ue.original_size(),
            compressed: Some(ue.compressed_size()),
            mtime,
            kind: ekind,
            mode: None,
            encrypted: ue.is_encrypted(),
            link: ue.link_target().map(str::to_owned),
        };
        let step = match v.entry(&e)? {
            Step::Read => {
                let mut inner: Option<unarc_rs::error::ArchiveError> = None;
                let step = v.body(&e, &mut |w: &mut dyn Write| {
                    let mut w = w;
                    arc.read_to(&ue, &mut w).map_err(|ae| {
                        // Keep a writer error (a cap reached) as is; remember decoder errors for the message.
                        let msg = ae.to_string();
                        inner = Some(ae);
                        io::Error::other(msg)
                    })
                });
                if let (Err(_), Some(ae)) = (&step, inner)
                    && is_password_error(&ae)
                {
                    anyhow::bail!("{}: encrypted member; no password was given", e.path);
                }
                step?
            }
            Step::Skip => {
                arc.skip(&ue).map_err(|e| err(kind, e))?;
                Step::Skip
            }
            Step::Stop => Step::Stop,
        };
        if step == Step::Stop {
            break;
        }
    }
    Ok(())
}
