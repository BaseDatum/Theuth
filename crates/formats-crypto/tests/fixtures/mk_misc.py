#!/usr/bin/env python3
"""Builds the .lnk (per [MS-SHLLINK]) and .torrent (BEP 3) fixtures plus their expected values (misc.expected.json).

Independent of the Rust parsers: the tests compare what they decode against the values written here.
"""
import hashlib
import json
import struct

EPOCH_DIFF = 11644473600  # seconds from 1601-01-01 to 1970-01-01


def filetime(unix):
    return (unix + EPOCH_DIFF) * 10_000_000


def utf16_str(s):
    return struct.pack("<H", len(s)) + s.encode("utf-16-le")


def build_lnk():
    created, accessed, written = 1767323045, 1767409445, 1767495845  # 2026-01-02/03/04 03:04:05Z
    flags = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80  # IDList, LinkInfo, strings, IsUnicode
    header = struct.pack(
        "<I16sIIQQQIiIH2sII",
        0x4C,
        bytes.fromhex("0114020000000000c000000000000046"),
        flags,
        0x20,  # FILE_ATTRIBUTE_ARCHIVE
        filetime(created),
        filetime(accessed),
        filetime(written),
        12345,
        2,
        1,  # SW_SHOWNORMAL
        0x0254,  # HOTKEY: 'T' + Ctrl
        b"\0\0",
        0,
        0,
    )
    assert len(header) == 0x4C
    # IDList: one root item (My Computer) and the terminator
    item = struct.pack("<H", 0x14) + bytes([0x1F, 0x50]) + bytes.fromhex("e04fd020ea3a6910a2d808002b30309d")
    idlist = item + b"\0\0"
    idlist_block = struct.pack("<H", len(idlist)) + idlist

    label = b"OS\0"
    volume = struct.pack("<IIII", 0x10 + len(label), 3, 0x1234ABCD, 0x10) + label
    base = b"C:\\Program Files\\Theuth\\theuth.exe\0"
    suffix = b"\0"
    hdr = 0x1C
    vol_off = hdr
    base_off = vol_off + len(volume)
    suffix_off = base_off + len(base)
    total = suffix_off + len(suffix)
    linkinfo = struct.pack("<IIIIIII", total, hdr, 0x1, vol_off, base_off, 0, suffix_off) + volume + base + suffix
    assert len(linkinfo) == total

    strings = b"".join(
        utf16_str(s)
        for s in [
            "Theuth launcher",
            ".\\theuth.exe",
            "C:\\Program Files\\Theuth",
            "--profile test",
            "C:\\Program Files\\Theuth\\theuth.ico",
        ]
    )
    machine = b"p50-test".ljust(16, b"\0")
    tracker = struct.pack("<IIII", 0x60, 0xA0000003, 0x58, 0) + machine + bytes(range(32)) + bytes(range(32, 64))
    assert len(tracker) == 0x60
    data = header + idlist_block + linkinfo + strings + tracker + b"\0\0\0\0"
    with open("shortcut.lnk", "wb") as f:
        f.write(data)
    return {
        "target": "C:\\Program Files\\Theuth\\theuth.exe",
        "arguments": "--profile test",
        "working_dir": "C:\\Program Files\\Theuth",
        "name": "Theuth launcher",
        "icon": "C:\\Program Files\\Theuth\\theuth.ico",
        "machine_id": "p50-test",
        "volume_label": "OS",
        "drive_serial": "1234-ABCD",
        "file_size": 12345,
        "created": "2026-01-02T03:04:05Z",
    }


def bencode(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, str):
        v = v.encode()
    if isinstance(v, bytes):
        return b"%d:%s" % (len(v), v)
    if isinstance(v, list):
        return b"l" + b"".join(bencode(x) for x in v) + b"e"
    if isinstance(v, dict):
        out = b"d"
        for k in sorted(v, key=lambda k: k.encode() if isinstance(k, str) else k):
            out += bencode(k) + bencode(v[k])
        return out + b"e"
    raise TypeError(v)


def pieces(blob, plen):
    return b"".join(hashlib.sha1(blob[i : i + plen]).digest() for i in range(0, len(blob), plen))


def build_torrents():
    plen = 16384
    files = [
        (["docs", "readme.txt"], b"theuth torrent fixture\n" * 100),
        (["data", "blob.bin"], bytes(range(256)) * 200),
        (["empty.txt"], b""),
    ]
    blob = b"".join(c for _, c in files)
    info = {
        "name": "theuth-fixture",
        "piece length": plen,
        "pieces": pieces(blob, plen),
        "files": [{"length": len(c), "path": p} for p, c in files],
    }
    meta = {
        "announce": "udp://tracker.example.org:6969/announce",
        "announce-list": [["udp://tracker.example.org:6969/announce"], ["https://tracker2.example.org/announce"]],
        "comment": "theuth test torrent",
        "created by": "mk_misc.py",
        "creation date": 1767323045,
        "url-list": ["https://seed.example.org/theuth-fixture/"],
        "info": info,
    }
    with open("multi.torrent", "wb") as f:
        f.write(bencode(meta))
    single_content = b"x" * 40000
    sinfo = {"name": "single.bin", "length": len(single_content), "piece length": plen, "pieces": pieces(single_content, plen), "private": 1}
    with open("single.torrent", "wb") as f:
        f.write(bencode({"announce": "https://tracker.example.org/announce", "info": sinfo}))
    return {
        "multi": {
            "info_hash": hashlib.sha1(bencode(info)).hexdigest(),
            "total_size": len(blob),
            "pieces": (len(blob) + plen - 1) // plen,
            "files": len(files),
        },
        "single": {"info_hash": hashlib.sha1(bencode(sinfo)).hexdigest(), "total_size": len(single_content)},
    }


expected = {"lnk": build_lnk(), "torrent": build_torrents()}
with open("misc.expected.json", "w") as f:
    json.dump(expected, f, indent=1, sort_keys=True)
