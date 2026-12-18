//! Windows animated cursors: a RIFF `ACON` file whose `LIST fram` holds one ICO/CUR per `icon` chunk, with an
//! `anih` header (frame and step counts, default rate in 1/60 s), optional `rate`/`seq ` tables and `LIST INFO`
//! names.

/// What an ANI holds; frames borrow the file's bytes.
pub(crate) struct Ani<'a> {
    pub frames: Vec<&'a [u8]>,
    pub steps: u32,
    pub rate_jiffies: Option<u32>,
    pub title: Option<String>,
    pub author: Option<String>,
}

/// Most frames read.
const MAX_FRAMES: usize = 4096;

fn chunks(mut b: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        if b.len() < 8 {
            return None;
        }
        let id = &b[..4];
        let len = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
        let body = b.get(8..8usize.checked_add(len)?).unwrap_or(&b[8..]);
        let next = (8 + len + (len & 1)).min(b.len());
        let out = (id, body);
        b = &b[next..];
        Some(out)
    })
}

fn text(b: &[u8]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    let mut s = String::from_utf8_lossy(&b[..end]).trim().to_owned();
    s.truncate(200);
    s
}

pub(crate) fn parse(b: &[u8]) -> Result<Ani<'_>, String> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"ACON" {
        return Err("not a RIFF ACON file".into());
    }
    let mut ani = Ani {
        frames: Vec::new(),
        steps: 0,
        rate_jiffies: None,
        title: None,
        author: None,
    };
    for (id, body) in chunks(&b[12..]) {
        match id {
            b"anih" if body.len() >= 36 => {
                let u =
                    |i: usize| u32::from_le_bytes(body[i..i + 4].try_into().unwrap_or_default());
                ani.steps = u(8);
                ani.rate_jiffies = Some(u(28)).filter(|r| *r > 0);
            }
            b"LIST" if body.len() >= 4 => match &body[..4] {
                b"fram" => {
                    for (cid, frame) in chunks(&body[4..]) {
                        if cid == b"icon" && ani.frames.len() < MAX_FRAMES {
                            ani.frames.push(frame);
                        }
                    }
                }
                b"INFO" => {
                    for (cid, v) in chunks(&body[4..]) {
                        match cid {
                            b"INAM" => ani.title = Some(text(v)).filter(|s| !s.is_empty()),
                            b"IART" => ani.author = Some(text(v)).filter(|s| !s.is_empty()),
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    if ani.frames.is_empty() {
        return Err("no icon frames".into());
    }
    Ok(ani)
}
