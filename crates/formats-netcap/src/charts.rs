//! Hand-built SVG charts: stacked throughput, protocol share, conversation graph and TCP flow sequence diagram.

use crate::analysis::{Analysis, CATS, NCAT};
use crate::util::{esc, human_bytes, human_rate};
use std::collections::HashMap;
use std::fmt::Write;
use std::net::IpAddr;

/// Tableau 10, one per category.
pub const PALETTE: [&str; NCAT] = [
    "#4e79a7", "#f28e2b", "#59a14f", "#b07aa1", "#e15759", "#76b7b2", "#edc948", "#ff9da7",
    "#9c755f", "#bab0ac",
];

const FONT: &str = "font-family=\"Helvetica, Arial, sans-serif\"";

fn nice_step(range: f64, ticks: usize) -> f64 {
    if range <= 0.0 || !range.is_finite() {
        return 1.0;
    }
    let raw = range / ticks.max(1) as f64;
    let mag = 10f64.powf(raw.log10().floor());
    let n = raw / mag;
    let f = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 2.5 {
        2.5
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    f * mag
}

fn fmt_secs(s: f64, step: f64) -> String {
    if step >= 1.0 {
        format!("{s:.0}")
    } else if step >= 0.1 {
        format!("{s:.1}")
    } else if step >= 0.01 {
        format!("{s:.2}")
    } else {
        format!("{s:.3}")
    }
}

fn header(w: u32, h: u32) -> String {
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" {FONT}>\n<rect width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>\n"
    )
}

/// Throughput chart parameters shared by a diff pair.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// Seconds on the x axis.
    pub span: f64,
    /// Bin width in seconds.
    pub bin: f64,
    /// Upper y limit in bit/s (None = auto).
    pub ymax: Option<f64>,
}

pub fn throughput_frame(span: f64) -> Frame {
    let span = if span > 0.0 { span } else { 1.0 };
    let bin = nice_step(span, 120).max(1e-4);
    Frame {
        span,
        bin,
        ymax: None,
    }
}

/// Peak stacked bit rate of `a` under `f` (for a shared y axis).
pub fn throughput_peak(a: &Analysis, f: Frame) -> f64 {
    a.series
        .bins(f.bin, f.span)
        .iter()
        .map(|b| b.iter().sum::<u64>() as f64 * 8.0 / f.bin)
        .fold(0.0, f64::max)
}

/// Stacked area chart of bit/s by traffic category over time since the first packet.
pub fn throughput_svg(a: &Analysis, title: &str, f: Frame) -> String {
    let (w, h) = (1200u32, 600u32);
    let (ml, mr, mt, mb) = (90.0, 190.0, 56.0, 64.0);
    let pw = w as f64 - ml - mr;
    let ph = h as f64 - mt - mb;
    let bins = a.series.bins(f.bin, f.span);
    let rates: Vec<[f64; NCAT]> = bins
        .iter()
        .map(|b| b.map(|x| x as f64 * 8.0 / f.bin))
        .collect();
    let peak = rates
        .iter()
        .map(|r| r.iter().sum::<f64>())
        .fold(0.0, f64::max);
    let ymax_raw = f.ymax.unwrap_or(peak).max(1.0);
    let ystep = nice_step(ymax_raw, 5);
    let ymax = (ymax_raw / ystep).ceil() * ystep;
    let xs = |t: f64| ml + t / f.span * pw;
    let ys = |v: f64| mt + ph - v / ymax * ph;

    let mut s = header(w, h);
    let _ = writeln!(
        s,
        "<text x=\"{ml}\" y=\"32\" font-size=\"22\" font-weight=\"bold\" fill=\"#222\">{}</text>",
        esc(title)
    );
    let _ = writeln!(
        s,
        "<text x=\"{}\" y=\"32\" font-size=\"14\" fill=\"#666\" text-anchor=\"end\">{} packets · {} · bin {}s</text>",
        ml + pw,
        a.packets,
        human_bytes(a.bytes),
        fmt_secs(f.bin, f.bin)
    );
    // grid + y labels
    let mut v = 0.0;
    while v <= ymax + ystep * 0.01 {
        let y = ys(v);
        let _ = writeln!(
            s,
            "<line x1=\"{ml}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"#e5e5e5\"/>",
            ml + pw
        );
        let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#555\" text-anchor=\"end\">{}</text>", ml - 8.0, y + 4.0, human_rate(v));
        v += ystep;
    }
    let xstep = nice_step(f.span, 8);
    let mut t = 0.0;
    while t <= f.span + xstep * 0.01 {
        let x = xs(t);
        let _ = writeln!(
            s,
            "<line x1=\"{x:.1}\" y1=\"{mt}\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"#f0f0f0\"/>",
            mt + ph
        );
        let _ = writeln!(s, "<text x=\"{x:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#555\" text-anchor=\"middle\">{}</text>", mt + ph + 20.0, fmt_secs(t, xstep));
        t += xstep;
    }
    let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"14\" fill=\"#333\" text-anchor=\"middle\">time since first packet (s)</text>", ml + pw / 2.0, h as f64 - 16.0);
    let _ = writeln!(s, "<text transform=\"translate(22,{:.1}) rotate(-90)\" font-size=\"14\" fill=\"#333\" text-anchor=\"middle\">throughput</text>", mt + ph / 2.0);

    // stacked areas: step shape per bin
    let present: Vec<usize> = (0..NCAT)
        .filter(|c| rates.iter().any(|r| r[*c] > 0.0))
        .collect();
    let mut base = vec![0.0f64; rates.len()];
    for &c in &present {
        let mut top = Vec::with_capacity(rates.len() * 2);
        let mut bot = Vec::with_capacity(rates.len() * 2);
        for (i, r) in rates.iter().enumerate() {
            let x0 = xs(i as f64 * f.bin);
            let x1 = xs(((i + 1) as f64 * f.bin).min(f.span));
            let b = base[i];
            let tv = b + r[c];
            top.push(format!("{x0:.1},{:.1}", ys(tv.min(ymax))));
            top.push(format!("{x1:.1},{:.1}", ys(tv.min(ymax))));
            bot.push(format!("{x0:.1},{:.1}", ys(b.min(ymax))));
            bot.push(format!("{x1:.1},{:.1}", ys(b.min(ymax))));
            base[i] = tv;
        }
        bot.reverse();
        let _ = writeln!(
            s,
            "<polygon points=\"{} {}\" fill=\"{}\" fill-opacity=\"0.88\" stroke=\"{}\" stroke-width=\"0.6\"/>",
            top.join(" "),
            bot.join(" "),
            PALETTE[c],
            PALETTE[c]
        );
    }
    let _ = writeln!(s, "<rect x=\"{ml}\" y=\"{mt}\" width=\"{pw:.1}\" height=\"{ph:.1}\" fill=\"none\" stroke=\"#999\"/>");
    // legend
    let lx = ml + pw + 20.0;
    let _ = writeln!(s, "<text x=\"{lx:.1}\" y=\"{:.1}\" font-size=\"14\" font-weight=\"bold\" fill=\"#333\">Traffic</text>", mt + 6.0);
    for (i, &c) in present.iter().rev().enumerate() {
        let y = mt + 24.0 + i as f64 * 26.0;
        let _ = writeln!(
            s,
            "<rect x=\"{lx:.1}\" y=\"{y:.1}\" width=\"16\" height=\"16\" fill=\"{}\"/>",
            PALETTE[c]
        );
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#333\">{} <tspan fill=\"#777\">{}</tspan></text>",
            lx + 22.0,
            y + 13.0,
            CATS[c],
            human_bytes(a.cat_bytes[c])
        );
    }
    if present.is_empty() {
        let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"18\" fill=\"#888\" text-anchor=\"middle\">no packets</text>", ml + pw / 2.0, mt + ph / 2.0);
    }
    s.push_str("</svg>\n");
    s
}

/// Category share (one 100% bar) plus the top protocols of the hierarchy by packets.
pub fn protocols_svg(a: &Analysis, title: &str) -> String {
    let mut protos: HashMap<String, (u64, u64)> = HashMap::new();
    for (path, (p, b)) in &a.hier {
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let e = protos.entry(name).or_default();
        // a protocol can appear under several parents (ipv4/tcp, ipv6/tcp): sum them
        e.0 += p;
        e.1 += b;
    }
    let mut rows: Vec<(String, (u64, u64))> = protos.into_iter().collect();
    rows.sort_by(|x, y| y.1 .0.cmp(&x.1 .0).then(x.0.cmp(&y.0)));
    rows.truncate(16);
    let (w, row_h) = (1200u32, 30.0);
    let h = (200.0 + rows.len() as f64 * row_h + 40.0) as u32;
    let mut s = header(w, h);
    let ml = 40.0;
    let pw = w as f64 - 2.0 * ml;
    let _ = writeln!(
        s,
        "<text x=\"{ml}\" y=\"34\" font-size=\"22\" font-weight=\"bold\" fill=\"#222\">{}</text>",
        esc(title)
    );
    let _ = writeln!(s, "<text x=\"{ml}\" y=\"62\" font-size=\"14\" fill=\"#555\">Share of bytes by traffic category</text>");
    let total: u64 = a.cat_bytes.iter().sum::<u64>().max(1);
    let mut x = ml;
    let mut lx = ml;
    for c in 0..NCAT {
        if a.cat_bytes[c] == 0 {
            continue;
        }
        let wd = a.cat_bytes[c] as f64 / total as f64 * pw;
        let _ = writeln!(
            s,
            "<rect x=\"{x:.1}\" y=\"74\" width=\"{wd:.1}\" height=\"40\" fill=\"{}\"/>",
            PALETTE[c]
        );
        let pct = a.cat_bytes[c] as f64 * 100.0 / total as f64;
        if wd > 60.0 {
            let _ = writeln!(s, "<text x=\"{:.1}\" y=\"99\" font-size=\"13\" fill=\"#fff\" text-anchor=\"middle\" font-weight=\"bold\">{pct:.0}%</text>", x + wd / 2.0);
        }
        x += wd;
        let label = format!("{} {pct:.1}%", CATS[c]);
        let _ = writeln!(
            s,
            "<rect x=\"{lx:.1}\" y=\"126\" width=\"14\" height=\"14\" fill=\"{}\"/>",
            PALETTE[c]
        );
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"138\" font-size=\"13\" fill=\"#333\">{}</text>",
            lx + 19.0,
            esc(&label)
        );
        lx += 30.0 + label.len() as f64 * 7.2;
    }
    let _ = writeln!(s, "<text x=\"{ml}\" y=\"180\" font-size=\"14\" fill=\"#555\">Protocols by packets (any layer)</text>");
    let maxp = rows.first().map(|r| r.1 .0).unwrap_or(1).max(1) as f64;
    let label_w = 120.0;
    let bar_w = pw - label_w - 220.0;
    for (i, (name, (p, b))) in rows.iter().enumerate() {
        let y = 194.0 + i as f64 * row_h;
        let wd = *p as f64 / maxp * bar_w;
        let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"14\" fill=\"#222\" text-anchor=\"end\">{}</text>", ml + label_w - 10.0, y + 15.0, esc(name));
        let _ = writeln!(s, "<rect x=\"{:.1}\" y=\"{y:.1}\" width=\"{wd:.1}\" height=\"20\" fill=\"#4e79a7\" rx=\"2\"/>", ml + label_w);
        let pct = *p as f64 * 100.0 / a.packets.max(1) as f64;
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#444\">{p} pkts ({pct:.1}%) · {}</text>",
            ml + label_w + wd + 8.0,
            y + 15.0,
            human_bytes(*b)
        );
    }
    s.push_str("</svg>\n");
    s
}

/// IP → DNS name from A/AAAA answers seen in the capture.
pub fn dns_names_by_ip(a: &Analysis) -> HashMap<IpAddr, String> {
    let mut m = HashMap::new();
    for (name, d) in &a.dns {
        for ans in &d.answers {
            if let Some(ip) = ans.strip_prefix("A ").or_else(|| ans.strip_prefix("AAAA ")) {
                if let Ok(ip) = ip.parse::<IpAddr>() {
                    m.entry(ip).or_insert_with(|| name.clone());
                }
            }
        }
    }
    m
}

/// Hosts on a circle, edges by conversation bytes (top `n` conversations).
pub fn conversations_svg(a: &Analysis, title: &str, n: usize) -> String {
    let convs = a.top_convs(n);
    let mut hosts: Vec<IpAddr> = Vec::new();
    let mut host_bytes: HashMap<IpAddr, u64> = HashMap::new();
    for ((x, y), c) in &convs {
        for ip in [x, y] {
            if !hosts.contains(ip) {
                hosts.push(*ip);
            }
            *host_bytes.entry(*ip).or_default() += c.bytes_ab + c.bytes_ba;
        }
    }
    hosts.sort_by(|p, q| host_bytes[q].cmp(&host_bytes[p]).then(p.cmp(q)));
    let names = dns_names_by_ip(a);
    let (w, h) = (1400u32, 1100u32);
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0 + 20.0);
    // Hubs (hosts in 3+ of the drawn conversations) go in the middle, the rest on a ring grouped by their hub, so
    // edges fan out instead of crossing the circle.
    let mut degree: HashMap<IpAddr, usize> = HashMap::new();
    for ((x, y), _) in &convs {
        *degree.entry(*x).or_default() += 1;
        *degree.entry(*y).or_default() += 1;
    }
    let hubs: Vec<IpAddr> = hosts
        .iter()
        .filter(|ip| degree[*ip] >= 3)
        .take(4)
        .copied()
        .collect();
    let hub_of = |ip: &IpAddr| -> usize {
        convs
            .iter()
            .filter_map(|((x, y), c)| {
                let other = if x == ip {
                    y
                } else if y == ip {
                    x
                } else {
                    return None;
                };
                hubs.iter()
                    .position(|hb| hb == other)
                    .map(|i| (i, c.bytes_ab + c.bytes_ba))
            })
            .max_by_key(|(_, b)| *b)
            .map(|(i, _)| i)
            .unwrap_or(usize::MAX)
    };
    let mut ring: Vec<IpAddr> = hosts
        .iter()
        .filter(|ip| !hubs.contains(ip))
        .copied()
        .collect();
    ring.sort_by_cached_key(|ip| (hub_of(ip), std::cmp::Reverse(host_bytes[ip]), *ip));
    let r = if ring.len() <= 2 { 220.0 } else { 400.0 };
    let mut pos: HashMap<IpAddr, (f64, f64)> = HashMap::new();
    for (i, ip) in hubs.iter().enumerate() {
        let p = if hubs.len() == 1 {
            (cx, cy)
        } else {
            let ang =
                -std::f64::consts::FRAC_PI_2 + i as f64 / hubs.len() as f64 * std::f64::consts::TAU;
            (cx + 150.0 * ang.cos(), cy + 150.0 * ang.sin())
        };
        pos.insert(*ip, p);
    }
    for (i, ip) in ring.iter().enumerate() {
        let ang = -std::f64::consts::FRAC_PI_2
            + i as f64 / ring.len().max(1) as f64 * std::f64::consts::TAU;
        pos.insert(*ip, (cx + r * ang.cos(), cy + r * ang.sin()));
    }
    let max_edge = convs
        .iter()
        .map(|(_, c)| c.bytes_ab + c.bytes_ba)
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let max_host = host_bytes.values().copied().max().unwrap_or(1).max(1) as f64;
    let mut s = header(w, h);
    let _ = writeln!(
        s,
        "<text x=\"30\" y=\"40\" font-size=\"24\" font-weight=\"bold\" fill=\"#222\">{}</text>",
        esc(title)
    );
    let _ = writeln!(
        s,
        "<text x=\"30\" y=\"66\" font-size=\"15\" fill=\"#666\">top {} of {} conversations by bytes · edge width ∝ bytes · node size ∝ host bytes</text>",
        convs.len(),
        a.convs.len()
    );
    for ((x, y), c) in &convs {
        let (p, q) = (pos[x], pos[y]);
        let bytes = (c.bytes_ab + c.bytes_ba) as f64;
        let sw = 1.5 + 14.0 * (bytes / max_edge).sqrt();
        let op = 0.35 + 0.5 * (bytes / max_edge).sqrt();
        let _ = writeln!(s, "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"#4e79a7\" stroke-opacity=\"{op:.2}\" stroke-width=\"{sw:.1}\" stroke-linecap=\"round\"/>", p.0, p.1, q.0, q.1);
    }
    // edge labels on the top edges only, to stay legible
    for ((x, y), c) in convs.iter().take(12) {
        // label nearer the leaf end so labels of a hub's edges do not pile up in the middle
        let (p, q) = if hubs.contains(y) {
            (pos[y], pos[x])
        } else {
            (pos[x], pos[y])
        };
        let t = if hubs.contains(x) || hubs.contains(y) {
            0.62
        } else {
            0.5
        };
        let (mx, my) = (p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t);
        let label = human_bytes(c.bytes_ab + c.bytes_ba);
        let wd = label.len() as f64 * 7.4 + 10.0;
        let _ = writeln!(s, "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{wd:.1}\" height=\"20\" rx=\"4\" fill=\"#ffffff\" fill-opacity=\"0.85\"/>", mx - wd / 2.0, my - 14.0);
        let _ = writeln!(s, "<text x=\"{mx:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#2b4a6f\" text-anchor=\"middle\">{label}</text>", my + 1.0);
    }
    for ip in &hosts {
        let (x, y) = pos[ip];
        let rad = 8.0 + 22.0 * (host_bytes[ip] as f64 / max_host).sqrt();
        let _ = writeln!(s, "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{rad:.1}\" fill=\"#f28e2b\" stroke=\"#ffffff\" stroke-width=\"2\"/>");
        // ring nodes: label outward from the centre; hubs: label below the node
        let (dx, dy) = (x - cx, y - cy);
        let (lx, ly, anchor) = if hubs.contains(ip) {
            (x, y + rad + 18.0, "middle")
        } else {
            let norm = (dx * dx + dy * dy).sqrt().max(1.0);
            let (lx, ly) = (x + dx / norm * (rad + 12.0), y + dy / norm * (rad + 12.0));
            let anchor = if dx.abs() < 40.0 {
                "middle"
            } else if dx > 0.0 {
                "start"
            } else {
                "end"
            };
            (
                lx,
                if dy < -40.0 {
                    ly - 8.0
                } else if dy > 40.0 {
                    ly + 14.0
                } else {
                    ly + 5.0
                },
                anchor,
            )
        };
        let halo = "paint-order=\"stroke\" stroke=\"#ffffff\" stroke-width=\"4\" stroke-linejoin=\"round\"";
        let _ = writeln!(s, "<text x=\"{lx:.1}\" y=\"{ly:.1}\" font-size=\"14\" font-weight=\"bold\" fill=\"#222\" text-anchor=\"{anchor}\" {halo}>{}</text>", esc(&ip.to_string()));
        if let Some(n) = names.get(ip) {
            let _ = writeln!(s, "<text x=\"{lx:.1}\" y=\"{:.1}\" font-size=\"12\" fill=\"#666\" text-anchor=\"{anchor}\" {halo}>{}</text>", ly + 15.0, esc(n));
        }
    }
    if hosts.is_empty() {
        let _ = writeln!(s, "<text x=\"{cx}\" y=\"{cy}\" font-size=\"20\" fill=\"#888\" text-anchor=\"middle\">no IP conversations</text>");
    }
    s.push_str("</svg>\n");
    s
}

/// Arrow colours of the sequence diagram: client data, server data, reset, handshake/close.
pub const SEQ_COLORS: [&str; 4] = ["#4e79a7", "#f28e2b", "#e15759", "#59a14f"];

/// One packet of a flow, for the sequence diagram.
pub struct SeqPkt {
    pub rel: f64,
    pub from_client: bool,
    pub label: String,
    pub color: &'static str,
}

/// Ladder diagram: client and server lifelines, one arrow per packet top to bottom.
pub fn flow_svg(
    title: &str,
    client: &str,
    server: &str,
    pkts: &[SeqPkt],
    omitted: usize,
) -> String {
    let row = 36.0;
    let top = 130.0;
    let w = 1200u32;
    let h = (top + pkts.len() as f64 * row + 70.0) as u32;
    let (xc, xs) = (330.0, 1050.0);
    let mut s = header(w, h);
    let _ = writeln!(
        s,
        "<text x=\"30\" y=\"36\" font-size=\"22\" font-weight=\"bold\" fill=\"#222\">{}</text>",
        esc(title)
    );
    s.push_str("<defs>");
    for c in SEQ_COLORS {
        let _ = write!(s, "<marker id=\"ah{}\" viewBox=\"0 0 10 10\" refX=\"10\" refY=\"5\" markerWidth=\"8\" markerHeight=\"8\" orient=\"auto\"><path d=\"M0,0 L10,5 L0,10 z\" fill=\"{c}\"/></marker>", &c[1..]);
    }
    s.push_str("</defs>\n");
    for (x, label, role) in [(xc, client, "client"), (xs, server, "server")] {
        let _ = writeln!(s, "<rect x=\"{:.1}\" y=\"62\" width=\"260\" height=\"44\" rx=\"6\" fill=\"#eef3f9\" stroke=\"#4e79a7\"/>", x - 130.0);
        let _ = writeln!(s, "<text x=\"{x:.1}\" y=\"80\" font-size=\"12\" fill=\"#666\" text-anchor=\"middle\">{role}</text>");
        let _ = writeln!(s, "<text x=\"{x:.1}\" y=\"98\" font-size=\"14\" font-weight=\"bold\" fill=\"#222\" text-anchor=\"middle\">{}</text>", esc(label));
        let _ = writeln!(s, "<line x1=\"{x:.1}\" y1=\"106\" x2=\"{x:.1}\" y2=\"{:.1}\" stroke=\"#bbb\" stroke-dasharray=\"4 4\"/>", h as f64 - 40.0);
    }
    let _ = writeln!(
        s,
        "<text x=\"30\" y=\"{:.1}\" font-size=\"12\" fill=\"#888\">time (s)</text>",
        top - 12.0
    );
    for (i, p) in pkts.iter().enumerate() {
        let y = top + i as f64 * row + row / 2.0;
        let (x1, x2) = if p.from_client { (xc, xs) } else { (xs, xc) };
        // label sits above its arrow; the arrow slopes down slightly (time runs downwards)
        let _ = writeln!(
            s,
            "<text x=\"30\" y=\"{:.1}\" font-size=\"12\" fill=\"#666\">{:.6}</text>",
            y + 8.0,
            p.rel
        );
        let _ = writeln!(s, "<line x1=\"{x1:.1}\" y1=\"{:.1}\" x2=\"{x2:.1}\" y2=\"{:.1}\" stroke=\"{}\" stroke-width=\"1.6\" marker-end=\"url(#ah{})\"/>", y + 2.0, y + 10.0, p.color, &p.color[1..]);
        let _ = writeln!(
            s,
            "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"12.5\" fill=\"#222\" text-anchor=\"middle\" paint-order=\"stroke\" stroke=\"#fff\" stroke-width=\"4\">{}</text>",
            (xc + xs) / 2.0,
            y - 4.0,
            esc(&p.label)
        );
    }
    if omitted > 0 {
        let _ = writeln!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"13\" fill=\"#888\" text-anchor=\"middle\">… {omitted} more packets not shown (raise max_packets)</text>", (xc + xs) / 2.0, h as f64 - 20.0);
    }
    s.push_str("</svg>\n");
    s
}
