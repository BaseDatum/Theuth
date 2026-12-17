//! Diagram formats: draw.io / diagrams.net (.drawio, .xml, .drawio.svg, .drawio.png)
//! and Microsoft Visio (.vsdx, .vsdm).

mod common;
pub mod drawio;
pub mod vsdx;

pub fn register(reg: &mut formats::Registry) {
    reg.add(Box::new(drawio::Drawio));
    reg.add(Box::new(vsdx::Vsdx));
}
