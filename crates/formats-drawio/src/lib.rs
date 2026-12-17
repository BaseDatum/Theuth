//! Diagram formats: draw.io / diagrams.net (.drawio, .xml, .drawio.svg, .drawio.png)
//! and Microsoft Visio (.vsdx, .vsdm; legacy binary .vsd read-only).

mod common;
pub mod drawio;
pub mod vsd;
pub mod vsdx;

pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(drawio::Drawio));
    reg.add(Box::new(vsdx::Vsdx));
    reg.add(Box::new(vsd::Vsd));
}
