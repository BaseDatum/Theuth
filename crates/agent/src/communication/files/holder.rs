//! 199 holder RPCs (`(holder, id)`; the RPC layer carries a call for another engine to
//! it): the card, a bounded thumbnail, and a no-clobber export. Bytes never leave as
//! base64 except the fitted thumbnail.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;

use super::{ContactFile, ContactFileThumbnail};
use crate::store::Store;
use crate::store::contact_files::{FileRow, Render};

/// Read at most this much for a thumbnail.
pub const THUMB_READ_MAX: u64 = 64 * 1024 * 1024;
/// Longest edge of a thumbnail.
const THUMB_EDGE: u32 = 512;

/// This engine as cards name it: its endpoint id and machine name.
pub async fn render(store: &Store) -> Render {
    Render {
        holder: store.engine().to_owned(),
        machine: crate::communication::mesh::engine_names().await.0,
    }
}

fn no_such(r: &Render) -> String {
    format!("no such file on {}", r.machine)
}

async fn row(store: &Store, r: &Render, id: &str) -> Result<FileRow, String> {
    store
        .contact_file(id)
        .await
        .map_err(|e| format!("{e:#}"))?
        .filter(|row| !row.exchange.starts_with("pending:"))
        .ok_or_else(|| no_such(r))
}

/// The bytes a card of `row` may show: the saved file (in), the clone or the original
/// (out). Never past the declared size.
fn local(row: &FileRow) -> Option<PathBuf> {
    match row.direction.as_str() {
        "in" => row
            .path
            .clone()
            .filter(|_| matches!(row.state.as_str(), "saved" | "received"))
            .map(Into::into),
        _ => row
            .clone
            .clone()
            .filter(|c| Path::new(c).exists())
            .or_else(|| Some(row.source.clone()))
            .map(Into::into),
    }
}

/// `contact_file(holder, id)` on the holder.
pub async fn card(store: &Store, r: &Render, id: &str) -> Result<ContactFile, String> {
    let row = row(store, r, id).await?;
    let alias = store
        .contact_alias(&row.contact_id)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(row.card(r, &alias))
}

/// `contact_file_thumbnail(holder, id)` on the holder: at most [`THUMB_READ_MAX`] read,
/// the guarded decoder fits it to 512 px; its actual MIME. Errors (`not an image`, `too
/// large for a thumbnail`) tell the card to show a type icon.
pub async fn thumbnail(
    store: &Store,
    r: &Render,
    id: &str,
) -> Result<ContactFileThumbnail, String> {
    let row = row(store, r, id).await?;
    let path = local(&row).ok_or_else(|| no_such(r))?;
    let declared = row.size.unwrap_or(i64::MAX) as u64;
    let missing = no_such(r);
    tokio::task::spawn_blocking(move || {
        let f = std::fs::File::open(&path).map_err(|_| missing)?;
        let len = f.metadata().map_err(|e| e.to_string())?.len().min(declared);
        if len > THUMB_READ_MAX {
            return Err("too large for a thumbnail".to_owned());
        }
        let mut bytes = Vec::with_capacity(len as usize);
        f.take(len)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let fitted =
            tools::images::fit(&bytes, THUMB_EDGE).map_err(|_| "not an image".to_owned())?;
        Ok(ContactFileThumbnail {
            mime: fitted.mime.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(&fitted.bytes),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `contact_file_export(holder, id, dest)` on the holder: a copy of the saved file at
/// `dest`, which must not exist (never replaced). SEC-A6: the copy is written beside `dest`
/// as `0600` (Unix) with quarantine set and read back, then linked into place without
/// clobbering, so `dest` never shows a copy without either.
pub async fn export(store: &Store, r: &Render, id: &str, dest: PathBuf) -> Result<PathBuf, String> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    let row = row(store, r, id).await?;
    let src = local(&row)
        .filter(|_| row.direction == "in")
        .ok_or_else(|| no_such(r))?;
    if !dest.is_absolute() {
        return Err(format!("{} is not an absolute path", dest.display()));
    }
    let missing = no_such(r);
    tokio::task::spawn_blocking(move || {
        let fail = |e: std::io::Error| format!("{}: {e}", dest.display());
        if dest.symlink_metadata().is_ok() {
            return Err(format!("{} exists", dest.display()));
        }
        let mut from = std::fs::File::open(&src).map_err(|_| missing)?;
        let tmp = dest.with_file_name(format!(".theuth-export-{}", uuid::Uuid::new_v4().simple()));
        let mut open = std::fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        open.mode(0o600);
        let mut to = open.open(&tmp).map_err(fail)?;
        let value = super::disk::quarantine_value(
            chrono::Utc::now().timestamp().max(0) as u64,
            uuid::Uuid::new_v4(),
        );
        let written = super::disk::quarantine(&to, &value)
            .and_then(|()| std::io::copy(&mut from, &mut to))
            .and_then(|_| to.sync_all())
            .and_then(|()| std::fs::hard_link(&tmp, &dest));
        drop(to);
        let _ = std::fs::remove_file(&tmp);
        match written {
            Ok(()) => Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(format!("{} exists", dest.display()))
            }
            Err(e) => Err(fail(e)),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// What a holder RPC that needs a platform with `disk` answers elsewhere.
pub const UNAVAILABLE: &str = "contact files need a unix engine";

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (Store, crate::TestDir, Render) {
        let d = crate::test_dir("holder");
        let store = Store::open(&d.path().join("sessions.sqlite"), None)
            .await
            .unwrap();
        let r = Render {
            holder: "h".into(),
            machine: "Mac".into(),
        };
        (store, d, r)
    }

    fn saved(id: &str, path: &Path, size: usize) -> FileRow {
        FileRow {
            id: id.into(),
            direction: "in".into(),
            session: "s".into(),
            exchange: "e".into(),
            contact_id: "rec".into(),
            name: "x".into(),
            media_type: "image/png".into(),
            size: Some(size as i64),
            source: "iroh://h/a2a/files/0".into(),
            path: Some(path.to_string_lossy().into_owned()),
            state: "received".into(),
            ..Default::default()
        }
    }

    fn png() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(1024, 600, image::Rgb([200, 10, 10]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// A picture is fitted to 512 px with its actual MIME; a non-image and an oversize
    /// file are refused (the card falls back to an icon); an unknown id names the machine.
    #[tokio::test]
    async fn thumbnails_are_bounded_and_fall_back() {
        let (store, d, r) = fixture().await;
        let pic = d.path().join("p.png");
        std::fs::write(&pic, png()).unwrap();
        let text = d.path().join("t.txt");
        std::fs::write(&text, b"hello").unwrap();
        let big = d.path().join("big.png");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(THUMB_READ_MAX + 1)
            .unwrap();
        let rows = [
            saved(&"1".repeat(32), &pic, png().len()),
            saved(&"2".repeat(32), &text, 5),
            saved(&"3".repeat(32), &big, THUMB_READ_MAX as usize + 1),
        ];
        store.insert_contact_files(&rows).await.unwrap();
        let t = thumbnail(&store, &r, &rows[0].id).await.unwrap();
        assert_eq!(t.mime, "image/png");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(t.data)
            .unwrap();
        let img = image::load_from_memory(&raw).unwrap();
        assert_eq!((img.width(), img.height()), (512, 300));
        assert_eq!(
            thumbnail(&store, &r, &rows[1].id).await.unwrap_err(),
            "not an image"
        );
        assert_eq!(
            thumbnail(&store, &r, &rows[2].id).await.unwrap_err(),
            "too large for a thumbnail"
        );
        assert_eq!(
            thumbnail(&store, &r, &"9".repeat(32)).await.unwrap_err(),
            "no such file on Mac"
        );
    }

    /// Export copies the saved bytes, `0600` (Unix) and quarantined like the received file (SEC-A6),
    /// leaves no temporary beside it, and never replaces an existing file.
    #[tokio::test]
    async fn export_never_clobbers() {
        let (store, d, r) = fixture().await;
        let src = d.path().join("report.pdf");
        std::fs::write(&src, b"ours").unwrap();
        let row = saved(&"4".repeat(32), &src, 4);
        store
            .insert_contact_files(std::slice::from_ref(&row))
            .await
            .unwrap();
        let out = d.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let dest = out.join("out.pdf");
        assert_eq!(
            export(&store, &r, &row.id, dest.clone()).await.unwrap(),
            dest
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"ours");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            std::fs::read_dir(&out).unwrap().count(),
            1,
            "no temporary left"
        );
        #[cfg(target_os = "macos")]
        {
            let q = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&dest)
                .output()
                .unwrap();
            let q = String::from_utf8(q.stdout).unwrap();
            assert!(q.starts_with("0081;") && q.contains(";theuth;"), "{q:?}");
        }
        #[cfg(windows)]
        {
            let mut ads = dest.as_os_str().to_os_string();
            ads.push(":Zone.Identifier");
            assert_eq!(
                std::fs::read_to_string(&ads).unwrap(),
                super::super::disk::ZONE_IDENTIFIER
            );
        }
        std::fs::write(&dest, b"theirs").unwrap();
        let e = export(&store, &r, &row.id, dest.clone()).await.unwrap_err();
        assert_eq!(e, format!("{} exists", dest.display()));
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs");
    }
}
