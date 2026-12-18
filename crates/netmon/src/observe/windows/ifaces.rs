//! Interface counters from `GetIfTable2` (no elevation). Filter-driver layers (`…-WFP Native MAC Layer
//! LightWeight Filter-0000` and friends, which repeat their adapter's counters) and interfaces that are not up are
//! left out.

use windows_sys::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;

use super::proc::from_wide;
use crate::observe::IfaceSource;
use crate::types::IfaceCounters;

/// `InterfaceAndOperStatusFlags` bit of a filter interface.
const FILTER_INTERFACE: u8 = 0b10;

/// Whether a row is a real, up interface.
pub(super) fn wanted(flags: u8, oper_up: bool) -> bool {
    oper_up && flags & FILTER_INTERFACE == 0
}

fn counters(r: &MIB_IF_ROW2, ts: i64) -> IfaceCounters {
    IfaceCounters {
        ts,
        name: from_wide(&r.Alias),
        bytes_in: r.InOctets,
        bytes_out: r.OutOctets,
        packets_in: r.InUcastPkts.saturating_add(r.InNUcastPkts),
        packets_out: r.OutUcastPkts.saturating_add(r.OutNUcastPkts),
    }
}

/// The `GetIfTable2` interface source.
pub(super) struct IfTable;

impl IfaceSource for IfTable {
    fn poll(&mut self) -> anyhow::Result<Vec<IfaceCounters>> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: on success `table` points to a table we free below.
        let rc = unsafe { GetIfTable2(&mut table) };
        if rc != 0 || table.is_null() {
            anyhow::bail!(
                "GetIfTable2 failed: {}",
                std::io::Error::from_raw_os_error(rc as i32)
            );
        }
        let ts = super::now_ms();
        // SAFETY: the table holds `NumEntries` rows starting at `Table`.
        let rows = unsafe {
            let n = (*table).NumEntries as usize;
            std::slice::from_raw_parts(std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>(), n)
        };
        let out = rows
            .iter()
            .filter(|r| {
                wanted(
                    r.InterfaceAndOperStatusFlags._bitfield,
                    r.OperStatus == IfOperStatusUp,
                )
            })
            .map(|r| counters(r, ts))
            .collect();
        // SAFETY: allocated by GetIfTable2, freed once; `rows` is not used after this.
        unsafe { FreeMibTable(table.cast()) };
        Ok(out)
    }
}
