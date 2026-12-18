use serde_json::json;

use super::*;

fn frame() -> Frame {
    Frame {
        ts_unix_ns: 1_766_000_000_123_456_789,
        capture_id: 7,
        linktype: DLT_PKTAP,
        iface_idx: 2,
        orig_len: 1514,
        pid: Some(412),
        comm: "Safari".into(),
        data: vec![0xde, 0xad, 0xbe, 0xef],
    }
}

fn roundtrip(m: Message) {
    let bytes = encode(&m).unwrap();
    let (back, used) = decode(&bytes).unwrap().unwrap();
    assert_eq!(back, m);
    assert_eq!(used, bytes.len());
    let mut r = bytes.as_slice();
    assert_eq!(read_message(&mut r).unwrap(), Some(m));
    assert_eq!(read_message(&mut r).unwrap(), None);
}

#[test]
fn every_kind_round_trips() {
    roundtrip(Message::Control(Control::Request(Request {
        id: 1,
        op: Op::Hello {
            proto: PROTO_VERSION,
            client: "t 2.49".into(),
        },
    })));
    roundtrip(Message::Control(Control::Request(Request {
        id: 2,
        op: Op::ListIfaces,
    })));
    roundtrip(Message::Control(Control::Request(Request {
        id: 3,
        op: Op::Start(Start {
            capture_id: 7,
            stream: Stream::Packets,
            iface: Some("en0".into()),
            bpf: Some("udp port 53".into()),
            snaplen: 262_144,
            want_pid: true,
            backend: None,
        }),
    })));
    roundtrip(Message::Control(Control::Request(Request {
        id: 4,
        op: Op::Stop { capture_id: 7 },
    })));
    roundtrip(Message::Control(Control::Response(Response {
        id: 4,
        ok: false,
        result: Value::Null,
        error: Some("no such capture".into()),
    })));
    roundtrip(Message::Control(Control::Event(Event {
        capture_id: 7,
        event: EventKind::Dropped,
        detail: json!({"drops": 3}),
    })));
    roundtrip(Message::Frame(frame()));
    roundtrip(Message::Frame(Frame {
        pid: None,
        comm: String::new(),
        data: vec![],
        ..frame()
    }));
    let mut props = BTreeMap::new();
    props.insert("QueryName".into(), PropValue::Str("example.com".into()));
    props.insert("QueryType".into(), PropValue::UInt(1));
    props.insert("Delta".into(), PropValue::Int(-5));
    roundtrip(Message::Record(Record {
        capture_id: 8,
        provider: "Microsoft-Windows-DNS-Client".into(),
        event_id: 3008,
        ts_unix_ns: 1,
        pid: 99,
        props,
    }));
}

#[test]
fn control_json_is_the_documented_shape() {
    let bytes = encode(&Message::Control(Control::Request(Request {
        id: 1,
        op: Op::Hello {
            proto: 1,
            client: "t".into(),
        },
    })))
    .unwrap();
    assert_eq!(bytes[4], KIND_CONTROL);
    let v: Value = serde_json::from_slice(&bytes[5..]).unwrap();
    assert_eq!(
        v,
        json!({"type": "request", "id": 1, "op": {"type": "hello", "proto": 1, "client": "t"}})
    );
    let status: Control =
        serde_json::from_value(json!({"type": "request", "id": 2, "op": {"type": "status"}}))
            .unwrap();
    assert_eq!(
        status,
        Control::Request(Request {
            id: 2,
            op: Op::Status
        })
    );
}

#[test]
fn frame_header_layout_is_little_endian() {
    let b = encode(&Message::Frame(frame())).unwrap();
    assert_eq!(
        u32::from_le_bytes(b[..4].try_into().unwrap()) as usize,
        b.len() - 4
    );
    assert_eq!(b[4], KIND_FRAME);
    let p = &b[5..];
    assert_eq!(
        u64::from_le_bytes(p[..8].try_into().unwrap()),
        1_766_000_000_123_456_789
    );
    assert_eq!(u32::from_le_bytes(p[8..12].try_into().unwrap()), 7);
    assert_eq!(u16::from_le_bytes(p[12..14].try_into().unwrap()), DLT_PKTAP);
    assert_eq!(i32::from_le_bytes(p[20..24].try_into().unwrap()), 412);
    assert_eq!(p[24], 6);
    assert_eq!(&p[25..31], b"Safari");
    assert_eq!(&p[31..], &[0xde, 0xad, 0xbe, 0xef]);
    let none = encode(&Message::Frame(Frame {
        pid: None,
        ..frame()
    }))
    .unwrap();
    assert_eq!(
        i32::from_le_bytes(none[5 + 20..5 + 24].try_into().unwrap()),
        -1
    );
}

#[test]
fn long_comm_is_cut_at_a_char_boundary() {
    let comm = "é".repeat(200); // 400 bytes
    let b = encode(&Message::Frame(Frame { comm, ..frame() })).unwrap();
    let Message::Frame(f) = decode(&b).unwrap().unwrap().0 else {
        panic!()
    };
    assert_eq!(f.comm.len(), 254);
    assert_eq!(f.data, frame().data);
}

#[test]
fn oversize_is_rejected_both_ways() {
    let big = Frame {
        data: vec![0; MAX_MESSAGE],
        ..frame()
    };
    assert!(matches!(
        encode(&Message::Frame(big)),
        Err(ProtoError::Size(_))
    ));
    let mut hdr = ((MAX_MESSAGE + 1) as u32).to_le_bytes().to_vec();
    hdr.push(KIND_CONTROL);
    assert!(matches!(decode(&hdr), Err(ProtoError::Size(n)) if n == MAX_MESSAGE + 1));
    assert!(matches!(
        read_message(&mut hdr.as_slice()),
        Err(ProtoError::Size(_))
    ));
    let zero = 0u32.to_le_bytes();
    assert!(matches!(decode(&zero), Err(ProtoError::Size(0))));
}

#[test]
fn truncated_and_malformed_input_is_rejected() {
    let b = encode(&Message::Frame(frame())).unwrap();
    // Not all in yet: the streaming decoder waits, the reader errors.
    assert!(decode(&b[..2]).unwrap().is_none());
    assert!(decode(&b[..b.len() - 1]).unwrap().is_none());
    assert!(matches!(
        read_message(&mut &b[..b.len() - 1]),
        Err(ProtoError::Truncated("body"))
    ));
    assert!(matches!(
        read_message(&mut &b[..2]),
        Err(ProtoError::Truncated("length"))
    ));
    // Declared lengths that lie about the content.
    let mut short = vec![];
    short.extend_from_slice(&10u32.to_le_bytes());
    short.push(KIND_FRAME);
    short.extend_from_slice(&[0; 9]);
    assert!(matches!(
        decode(&short),
        Err(ProtoError::Truncated("frame header"))
    ));
    let mut comm = b.clone();
    comm[5 + 24] = 255; // comm_len past the end
    assert!(matches!(
        decode(&comm),
        Err(ProtoError::Truncated("frame comm"))
    ));
    let mut kind = b.clone();
    kind[4] = 9;
    assert!(matches!(decode(&kind), Err(ProtoError::Kind(9))));
    let mut json = 3u32.to_le_bytes().to_vec();
    json.extend_from_slice(&[KIND_CONTROL, b'{', b'x']);
    assert!(matches!(decode(&json), Err(ProtoError::Json(_))));
}
