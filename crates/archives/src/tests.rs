use std::io::{Cursor, Write};
use std::path::PathBuf;

use super::*;

fn fixture(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn kind_of(bytes: &[u8], name: &str) -> Kind {
    match detect(&bytes[..bytes.len().min(HEAD_BYTES)], name) {
        Some(Detected::Container(k)) => k,
        other => panic!("{name}: detected {other:?}"),
    }
}

fn listing(bytes: &[u8], name: &str) -> Listing {
    list(
        &mut Cursor::new(bytes),
        kind_of(bytes, name),
        MAX_ENTRIES,
        &Limits::default(),
    )
    .unwrap()
}

fn paths(l: &Listing) -> Vec<&str> {
    l.entries.iter().map(|e| e.path.as_str()).collect()
}

fn member(bytes: &[u8], name: &str, path: &str) -> anyhow::Result<Member> {
    read_member(
        &mut Cursor::new(bytes),
        kind_of(bytes, name),
        path,
        1 << 20,
        &Limits::default(),
    )
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in files {
        if name.ends_with('/') {
            w.add_directory(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
        } else {
            w.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body).unwrap();
        }
    }
    w.finish().unwrap().into_inner()
}

fn tar_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (name, body) in files {
        let mut h = tar::Header::new_ustar();
        h.set_size(body.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, name, *body).unwrap();
    }
    b.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).unwrap();
    e.finish().unwrap()
}

#[test]
fn zip_family_lists_reads_and_finds_the_manifest() {
    let z = zip_of(&[
        ("META-INF/", b""),
        ("META-INF/MANIFEST.MF", b"Main-Class: Hello\n"),
        ("Hello.class", b"\xca\xfe"),
    ]);
    for name in ["a.jar", "a.whl", "a.bin", "noext"] {
        let l = listing(&z, name);
        assert_eq!(l.format, "zip");
        assert_eq!(
            paths(&l),
            ["META-INF/", "META-INF/MANIFEST.MF", "Hello.class"]
        );
        assert_eq!((l.files, l.dirs, l.total_entries), (2, 1, 3));
        assert_eq!(l.manifest.as_deref(), Some("META-INF/MANIFEST.MF"));
    }
    let m = member(&z, "a.jar", "./META-INF/MANIFEST.MF").unwrap();
    assert_eq!(m.bytes, b"Main-Class: Hello\n");
    assert!(!m.truncated);
    assert!(
        member(&z, "a.jar", "META-INF")
            .unwrap_err()
            .to_string()
            .contains("directory")
    );
    assert!(
        member(&z, "a.jar", "nope")
            .unwrap_err()
            .to_string()
            .contains("no such member")
    );
}

#[test]
fn read_member_caps_the_body() {
    let z = zip_of(&[("big.txt", &[b'x'; 10_000])]);
    let m = read_member(
        &mut Cursor::new(&z),
        Kind::Zip,
        "big.txt",
        100,
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(m.bytes.len(), 100);
    assert!(m.truncated);
    assert_eq!(m.size, 10_000);
}

#[test]
fn crx_v2_and_v3_headers_are_skipped() {
    let z = zip_of(&[("manifest.json", b"{\"name\":\"x\"}")]);
    let mut v3 = b"Cr24".to_vec();
    v3.extend(3u32.to_le_bytes());
    v3.extend(5u32.to_le_bytes());
    v3.extend(b"proto");
    v3.extend(&z);
    let mut v2 = b"Cr24".to_vec();
    v2.extend(2u32.to_le_bytes());
    v2.extend(3u32.to_le_bytes());
    v2.extend(2u32.to_le_bytes());
    v2.extend(b"keysg");
    v2.extend(&z);
    for crx in [v2, v3] {
        let l = listing(&crx, "x.crx");
        assert_eq!(l.format, "crx");
        assert_eq!(l.manifest.as_deref(), Some("manifest.json"));
        assert_eq!(
            member(&crx, "x.crx", "manifest.json").unwrap().bytes,
            b"{\"name\":\"x\"}"
        );
    }
}

#[test]
fn tar_family_by_content_and_by_name() {
    let t = tar_of(&[
        ("pkg/Cargo.toml", b"[package]\n"),
        ("pkg/src/lib.rs", b"//! hi\n"),
    ]);
    let l = listing(&t, "x.tar");
    assert_eq!(l.format, "tar");
    assert_eq!(paths(&l), ["pkg/Cargo.toml", "pkg/src/lib.rs"]);
    assert_eq!(l.manifest.as_deref(), Some("pkg/Cargo.toml"));
    let gz = gzip(&t);
    assert_eq!(listing(&gz, "serde-1.0.0.crate").format, "tar.gz");
    assert_eq!(detect(&gz, "blob.gz"), Some(Detected::Stream(Codec::Gzip)));
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("blob.gz");
    std::fs::write(&p, &gz).unwrap();
    assert_eq!(
        detect_path(&p).unwrap(),
        Some(Detected::Container(Kind::Tar(Some(Codec::Gzip))))
    );
    assert_eq!(
        member(&gz, "x.tgz", "pkg/src/lib.rs").unwrap().bytes,
        b"//! hi\n"
    );
    for (f, fmt) in [("sample.tar.xz", "tar.xz"), ("sample.tar.zst", "tar.zst")] {
        let b = fixture(f);
        let l = listing(&b, f);
        assert_eq!(l.format, fmt);
        assert!(paths(&l).contains(&"pkg/hello.txt"), "{f}: {:?}", paths(&l));
        assert_eq!(
            member(&b, f, "pkg/hello.txt").unwrap().bytes,
            b"hello tar\n"
        );
    }
}

#[test]
fn single_streams_decompress() {
    let want = b"plain text inside\n";
    for (f, codec) in [
        ("note.txt.xz", Codec::Xz),
        ("note.txt.zst", Codec::Zstd),
        ("note.txt.lzma", Codec::Lzma),
    ] {
        let b = fixture(f);
        assert_eq!(detect(&b, f), Some(Detected::Stream(codec)), "{f}");
        let d = decompress(
            &mut &b[..],
            codec,
            b.len() as u64,
            1 << 20,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(d.bytes, want, "{f}");
        assert!(!d.truncated);
    }
    let gz = gzip(want);
    let d = decompress(
        &mut &gz[..],
        Codec::Gzip,
        gz.len() as u64,
        5,
        &Limits::default(),
    )
    .unwrap();
    assert_eq!((d.bytes.as_slice(), d.truncated), (&b"plain"[..], true));
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
    bz.write_all(want).unwrap();
    let bz = bz.finish().unwrap();
    assert_eq!(detect(&bz, "x.bz2"), Some(Detected::Stream(Codec::Bzip2)));
    assert_eq!(
        decompress(&mut &bz[..], Codec::Bzip2, 0, 1 << 20, &Limits::default())
            .unwrap()
            .bytes,
        want
    );
    let z = fixture("LICENSE.Z");
    assert_eq!(
        detect(&z, "LICENSE.Z"),
        Some(Detected::Stream(Codec::Compress))
    );
    let d = decompress(
        &mut &z[..],
        Codec::Compress,
        z.len() as u64,
        1 << 20,
        &Limits::default(),
    )
    .unwrap();
    assert!(
        String::from_utf8_lossy(&d.bytes).contains("License"),
        "{:?}",
        &d.bytes[..80.min(d.bytes.len())]
    );
}

#[test]
fn ratio_bomb_is_refused() {
    let gz = gzip(&vec![0u8; 8 << 20]);
    let limits = Limits {
        max_ratio: 100,
        ..Limits::default()
    };
    let err = decompress(
        &mut &gz[..],
        Codec::Gzip,
        gz.len() as u64,
        16 << 20,
        &limits,
    )
    .unwrap_err();
    assert!(err.to_string().contains("bomb"), "{err}");
    let limits = Limits {
        max_unpacked: 2 << 20,
        ..Limits::default()
    };
    let t = gzip(&tar_of(&[("zeros", &vec![0u8; 4 << 20])]));
    let err = list(
        &mut Cursor::new(&t),
        Kind::Tar(Some(Codec::Gzip)),
        10,
        &limits,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("bomb"), "{err:#}");
}

#[test]
fn deadline_stops_a_walk() {
    let t = tar_of(&[("a", b"1"), ("b", b"2")]);
    let limits = Limits {
        deadline: Some(Instant::now()),
        ..Limits::default()
    };
    assert!(list(&mut Cursor::new(&t), Kind::Tar(None), 10, &limits).is_err());
}

fn ar_of(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = ::ar::Builder::new(Vec::new());
    for (name, body) in members {
        b.append(
            &::ar::Header::new(name.as_bytes().to_vec(), body.len() as u64),
            *body,
        )
        .unwrap();
    }
    b.into_inner().unwrap()
}

#[test]
fn ar_and_deb() {
    let a = ar_of(&[("foo.o", b"\x7fELF"), ("bar.o", b"\x7fELF2")]);
    let l = listing(&a, "libx.a");
    assert_eq!((l.format, paths(&l)), ("ar", vec!["foo.o", "bar.o"]));
    assert_eq!(member(&a, "libx.a", "bar.o").unwrap().bytes, b"\x7fELF2");
    let control = gzip(&tar_of(&[(
        "./control",
        b"Package: hello\nVersion: 1.0\nArchitecture: arm64\nDescription: hi\n more\n",
    )]));
    let data = gzip(&tar_of(&[("./usr/bin/hello", b"#!/bin/sh\n")]));
    let deb = ar_of(&[
        ("debian-binary", b"2.0\n"),
        ("control.tar.gz", &control),
        ("data.tar.gz", &data),
    ]);
    let l = listing(&deb, "hello.deb");
    assert_eq!(l.format, "deb");
    assert_eq!(
        paths(&l),
        ["debian-binary", "control/control", "data/usr/bin/hello"]
    );
    assert_eq!(l.manifest.as_deref(), Some("control/control"));
    assert_eq!(l.meta["package"], "hello");
    assert_eq!(l.meta["version"], "1.0");
    assert_eq!(
        member(&deb, "hello.deb", "data/usr/bin/hello")
            .unwrap()
            .bytes,
        b"#!/bin/sh\n"
    );
}

#[test]
fn seven_z_rar_arj_cab() {
    for (f, fmt) in [
        ("non_solid.7z", "7z"),
        ("rar5_stored.rar", "rar"),
        ("rar3_compressed.rar", "rar"),
        ("method1.arj", "arj"),
        ("license_mszip.cab", "cab"),
    ] {
        let b = fixture(f);
        let l = listing(&b, f);
        assert_eq!(l.format, fmt, "{f}");
        assert!(l.files > 0, "{f}: {l:?}");
        let first = l
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::File && e.size > 0)
            .expect(f);
        let m = member(&b, f, &first.path).unwrap_or_else(|e| panic!("{f}: {e:#}"));
        assert_eq!(m.bytes.len() as u64, first.size, "{f}");
    }
}

#[test]
fn encrypted_archives_are_reported_not_guessed() {
    let b = fixture("encrypted.7z");
    let k = kind_of(&b, "encrypted.7z");
    match list(&mut Cursor::new(&b), k, 100, &Limits::default()) {
        Ok(l) => {
            let first = l
                .entries
                .iter()
                .find(|e| e.kind == EntryKind::File)
                .unwrap();
            let err = member(&b, "encrypted.7z", &first.path).unwrap_err();
            assert!(format!("{err:#}").contains("encrypted"), "{err:#}");
        }
        Err(e) => assert!(format!("{e:#}").contains("encrypted"), "{e:#}"),
    }
    let b = fixture("rar_header_encrypted.rar");
    let err = list(&mut Cursor::new(&b), Kind::Rar, 100, &Limits::default()).unwrap_err();
    assert!(format!("{err:#}").contains("encrypted"), "{err:#}");
}

/// A level-0 LHA header around a stored (`-lh0-`) member.
fn lzh_stored(name: &str, body: &[u8]) -> Vec<u8> {
    let crc = body.iter().fold(0u16, |mut crc, &b| {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            };
        }
        crc
    });
    let mut h = Vec::new();
    h.extend(b"-lh0-");
    h.extend((body.len() as u32).to_le_bytes());
    h.extend((body.len() as u32).to_le_bytes());
    h.extend(0x5a21_0000u32.to_le_bytes());
    h.push(0x20);
    h.push(0);
    h.push(name.len() as u8);
    h.extend(name.as_bytes());
    h.extend(crc.to_le_bytes());
    let sum = h.iter().fold(0u8, |s, &b| s.wrapping_add(b));
    let mut out = vec![h.len() as u8, sum];
    out.extend(h);
    out.extend(body);
    out.push(0);
    out
}

#[test]
fn lzh_stored_member() {
    let b = lzh_stored("HELLO.TXT", b"hello lzh\n");
    let l = listing(&b, "x.lzh");
    assert_eq!((l.format, paths(&l)), ("lzh", vec!["HELLO.TXT"]));
    assert_eq!(
        member(&b, "x.lzh", "HELLO.TXT").unwrap().bytes,
        b"hello lzh\n"
    );
}

#[test]
fn listing_cap_counts_the_rest() {
    let names: Vec<String> = (0..30).map(|i| format!("f{i}")).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let z = zip_of(&files);
    let l = list(&mut Cursor::new(&z), Kind::Zip, 10, &Limits::default()).unwrap();
    assert_eq!(
        (l.entries.len(), l.total_entries, l.truncated),
        (10, 30, true)
    );
}

#[test]
fn nested_archives_are_counted_not_opened() {
    let inner = zip_of(&[("deep.txt", b"x")]);
    let z = zip_of(&[("inner.zip", &inner), ("lib.a", b"!<arch>\n")]);
    let l = listing(&z, "outer.zip");
    assert_eq!(l.nested_archives, 1);
    assert_eq!(paths(&l), ["inner.zip", "lib.a"]);
}

#[test]
fn safe_rel_path_refuses_escapes() {
    for bad in [
        "../x",
        "a/../../x",
        "/etc/passwd",
        "\\\\server\\share",
        "C:/x",
        "c:x",
        "",
        "./",
        "a\0b",
        "..\\x",
    ] {
        assert_eq!(safe_rel_path(bad), None, "{bad:?}");
    }
    assert_eq!(
        safe_rel_path("./a//b/./c.txt"),
        Some(PathBuf::from("a/b/c.txt"))
    );
    assert_eq!(safe_rel_path("a\\b"), Some(PathBuf::from("a/b")));
}

#[test]
fn extract_is_guarded() {
    let z = zip_of(&[
        ("ok/a.txt", b"A"),
        ("../evil.txt", b"E"),
        ("/abs.txt", b"X"),
        ("ok/b.txt", b"B"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let r = extract(
        &mut Cursor::new(&z),
        Kind::Zip,
        &out,
        &ExtractOptions::default(),
    )
    .unwrap();
    assert_eq!(r.written, ["ok/a.txt", "ok/b.txt"]);
    assert_eq!(r.skipped.len(), 2, "{r:?}");
    assert!(!dir.path().join("evil.txt").exists());
    assert_eq!(std::fs::read(out.join("ok/a.txt")).unwrap(), b"A");
    // No overwrite unless asked.
    std::fs::write(out.join("ok/a.txt"), b"mine").unwrap();
    let r = extract(
        &mut Cursor::new(&z),
        Kind::Zip,
        &out,
        &ExtractOptions::default(),
    )
    .unwrap();
    assert!(r.written.is_empty());
    assert_eq!(std::fs::read(out.join("ok/a.txt")).unwrap(), b"mine");
    let opts = ExtractOptions {
        overwrite: true,
        members: vec!["ok/a.txt".into()],
        ..ExtractOptions::default()
    };
    let r = extract(&mut Cursor::new(&z), Kind::Zip, &out, &opts).unwrap();
    assert_eq!(r.written, ["ok/a.txt"]);
    assert_eq!(std::fs::read(out.join("ok/a.txt")).unwrap(), b"A");
    // Size cap.
    let big = zip_of(&[("one", &[1u8; 600]), ("two", &[2u8; 600])]);
    let out2 = dir.path().join("out2");
    let opts = ExtractOptions {
        max_total_bytes: 1000,
        ..ExtractOptions::default()
    };
    let r = extract(&mut Cursor::new(&big), Kind::Zip, &out2, &opts).unwrap();
    assert_eq!(r.written, ["one"]);
    assert!(r.stopped.as_deref().unwrap_or("").contains("cap"), "{r:?}");
}

#[cfg(unix)]
#[test]
fn extract_never_writes_links_or_through_them() {
    let mut b = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_ustar();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_size(0);
    b.append_link(&mut h, "link", "/etc").unwrap();
    let mut h = tar::Header::new_ustar();
    h.set_size(1);
    h.set_cksum();
    b.append_data(&mut h, "planted/x", &b"x"[..]).unwrap();
    let t = b.into_inner().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&elsewhere, out.join("planted")).unwrap();
    let r = extract(
        &mut Cursor::new(&t),
        Kind::Tar(None),
        &out,
        &ExtractOptions::default(),
    )
    .unwrap();
    assert!(r.written.is_empty(), "{r:?}");
    assert_eq!(r.skipped.len(), 2);
    assert!(std::fs::symlink_metadata(out.join("link")).is_err());
    assert!(!elsewhere.join("x").exists());
}

#[test]
fn detect_ambiguous_names_by_magic() {
    assert_eq!(
        detect(b"BOMStore\0\0\0\x01", "Assets.car"),
        Some(Detected::Container(Kind::BomStore))
    );
    assert_eq!(
        detect(b"xar!\0\x1c\0\x01", "x.pkg"),
        Some(Detected::Container(Kind::Xar))
    );
    assert_eq!(
        detect(b"!<arch>\nfoo.o/", "x.lib"),
        Some(Detected::Container(Kind::Ar))
    );
    assert_eq!(detect(b"plain text", "x.pkg"), None);
    assert_eq!(detect(b"plain text", "x.zip"), None);
    assert_eq!(detect(b"", "x.gz"), None);
}
