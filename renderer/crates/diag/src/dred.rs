//! Device-removed / DRED single-line report (`redstone-diag::dred`).
//!
//! A `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`) leaves nothing useful behind unless DRED was
//! armed before `D3D12CreateDevice`. The frozen renderer emits one greppable line from the
//! failure site (`native/src/dx12_device.cpp:1977-1981`, built by `deviceStatusText()` at
//! `:806-836`):
//!
//! ```text
//! [dx12-device] DEVICE LOST at mapBuffer: hr=HRESULT 0x887A0005 |
//!   GetDeviceRemovedReason=HRESULT 0x887A0005 | dred[0] cmdlist=… queue=… ops=… done=… |
//!   dred-pagefault=0x… pf-existing[0] type=… name=… | msg[12](…) |
//!   validation-recent: ERROR#… …
//! ```
//!
//! This module is the line builder and the immediate-flush channel. Collecting the data is
//! W2's job because it needs `ID3D12DeviceRemovedExtendedData` and `ID3D12InfoQueue`; W1 owns
//! the exact format, the `DXGI` error constants and the rule that the line is written
//! **immediately** (`write_forced`, cap-exempt) and returned so the JNI boundary can append
//! the same text to its error string, as required by
//! `renderer/docs/PORTING-MANIFEST-support.md` §1.
//!
//! The typed [`DredSummary`] / [`MessageSample`] inputs exist so W2 does not have to
//! re-invent the format at the D3D12 call site.

use crate::text::{self, VALIDATION_DESCRIPTION_BYTES};
use crate::validation;

/// Prefix the harness greps for. Never rename it.
pub const DEVICE_LOST_TAG: &str = "[dx12-device] DEVICE LOST";

/// `DXGI_ERROR_DEVICE_REMOVED`.
pub const DXGI_ERROR_DEVICE_REMOVED: u32 = 0x887A_0005;
/// `DXGI_ERROR_DEVICE_HUNG`.
pub const DXGI_ERROR_DEVICE_HUNG: u32 = 0x887A_0006;
/// `DXGI_ERROR_DEVICE_RESET`.
pub const DXGI_ERROR_DEVICE_RESET: u32 = 0x887A_0007;

/// Maximum command lists named in a DRED breadcrumb summary (`dx12_device.cpp:768`).
pub const MAX_BREADCRUMBS: usize = 12;

/// Maximum allocation nodes listed per page-fault list (`:799-800`).
pub const MAX_ALLOCATION_NODES: usize = 6;

/// Whether `hr` is one of the three device-removal HRESULTs that should produce the
/// device-lost line (`dx12_device.cpp:811-812`).
pub fn is_device_lost_hr(hr: u32) -> bool {
    matches!(
        hr,
        DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DEVICE_HUNG
    )
}

/// Format an HRESULT exactly like `hrText` (`dx12_device.cpp:383-387`).
pub fn hr_text(hr: u32) -> String {
    format!("HRESULT 0x{hr:08X}")
}

/// One DRED auto-breadcrumb node (`D3D12_AUTO_BREADCRUMB_NODE`), mapped by W2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Breadcrumb {
    /// `pCommandListDebugNameW`, if it was set.
    pub command_list: Option<String>,
    /// `pCommandQueueDebugNameW`, if it was set.
    pub queue: Option<String>,
    /// `BreadcrumbCount`.
    pub ops: u32,
    /// `*pLastBreadcrumbValue`, already clamped to `ops` by the caller.
    pub done: u32,
    /// `pCommandHistory[done]` and its numeric enum value, when `done < ops`.
    pub next_op: Option<(String, i32)>,
}

/// One DRED page-fault allocation node (`D3D12_DRED_ALLOCATION_NODE`), mapped by W2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllocationNode {
    /// `AllocationType`.
    pub allocation_type: i32,
    /// `ObjectNameW`, when set.
    pub name: Option<String>,
}

/// DRED page-fault output (`GetPageFaultAllocationOutput`), mapped by W2.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageFault {
    /// `PageFaultVA`.
    pub va: u64,
    /// Existing allocations whose VA ranges match.
    pub existing: Vec<AllocationNode>,
    /// Recently freed allocations whose VA ranges match (the use-after-free signal).
    pub freed: Vec<AllocationNode>,
}

/// A compact DRED summary; §1 of the support manifest caps the line at 12 breadcrumbs and
/// 6 + 6 allocation nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DredSummary {
    /// Auto-breadcrumb chain, in driver order.
    pub breadcrumbs: Vec<Breadcrumb>,
    /// `total` breadcrumb nodes seen; `shown` is capped by [`MAX_BREADCRUMBS`].
    pub total_nodes: Option<u32>,
    /// Page-fault output, when a fault was recorded.
    pub page_fault: Option<PageFault>,
}

impl DredSummary {
    /// Render the `"… | …"` tail segments, without the leading `|`.
    pub fn to_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for (index, breadcrumb) in self.breadcrumbs.iter().take(MAX_BREADCRUMBS).enumerate() {
            let mut part = format!(
                "dred[{index}] cmdlist={} queue={} ops={} done={}",
                named_or_unnamed(breadcrumb.command_list.as_deref()),
                named_or_unnamed(breadcrumb.queue.as_deref()),
                breadcrumb.ops,
                breadcrumb.done
            );
            if let Some((name, op)) = &breadcrumb.next_op {
                part.push_str(&format!(" nextOp={name}({op})"));
            }
            parts.push(part);
        }
        if let Some(total) = self.total_nodes.filter(|total| *total > 0) {
            let shown = self.breadcrumbs.len().min(MAX_BREADCRUMBS);
            if shown < total as usize {
                parts.push(format!("dredNodes={total}(shown={shown})"));
            } else {
                parts.push(format!("dredNodes={total}"));
            }
        }
        if let Some(page_fault) = &self.page_fault {
            parts.push(format!("dred-pagefault=0x{:X}", page_fault.va));
            push_allocation_nodes(&mut parts, &page_fault.existing, "pf-existing");
            push_allocation_nodes(&mut parts, &page_fault.freed, "pf-freed");
        }
        parts.join(" | ")
    }
}

fn named_or_unnamed(name: Option<&str>) -> &str {
    match name {
        Some(name) if !name.is_empty() => name,
        _ => "<unnamed>",
    }
}

fn push_allocation_nodes(parts: &mut Vec<String>, nodes: &[AllocationNode], tag: &str) {
    for (index, node) in nodes.iter().take(MAX_ALLOCATION_NODES).enumerate() {
        let mut part = format!("{tag}[{index}] type={}", node.allocation_type);
        if let Some(name) = node.name.as_deref().filter(|name| !name.is_empty()) {
            part.push_str(" name=");
            part.push_str(name);
        }
        parts.push(part);
    }
}

/// One stored InfoQueue message included in the device-lost report
/// (`dx12_device.cpp:816-830` keeps the last 24).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageSample {
    /// Index of the message in the queue when it was copied.
    pub index: u64,
    /// `pDescription`.
    pub description: String,
}

/// The device-lost line builder.
///
/// ```ignore
/// let line = DeviceLostReport::new("mapBuffer", hr)
///     .with_removed_reason(reason)
///     .with_dred(&dred)
///     .with_messages(&messages)
///     .report();
/// // `line` is also appended to the JNI error string by the caller.
/// ```
#[derive(Debug, Clone)]
pub struct DeviceLostReport<'a> {
    site: &'a str,
    hr: u32,
    removed_reason: Option<u32>,
    dred: Option<&'a DredSummary>,
    messages: &'a [MessageSample],
    include_validation_recent: bool,
}

impl<'a> DeviceLostReport<'a> {
    /// Start a report for failure site `site` and the failing HRESULT.
    pub fn new(site: &'a str, hr: u32) -> Self {
        Self {
            site,
            hr,
            removed_reason: None,
            dred: None,
            messages: &[],
            include_validation_recent: true,
        }
    }

    /// Add `GetDeviceRemovedReason` (call `ID3D12Device::GetDeviceRemovedReason`; W2).
    pub fn with_removed_reason(mut self, reason: u32) -> Self {
        self.removed_reason = Some(reason);
        self
    }

    /// Add the DRED auto-breadcrumb / page-fault summary.
    pub fn with_dred(mut self, dred: &'a DredSummary) -> Self {
        self.dred = Some(dred);
        self
    }

    /// Add the last InfoQueue messages copied by W2.
    pub fn with_messages(mut self, messages: &'a [MessageSample]) -> Self {
        self.messages = messages;
        self
    }

    /// Omit the `validation-recent:` segment (the default includes it when a session is active).
    pub fn without_validation_recent(mut self) -> Self {
        self.include_validation_recent = false;
        self
    }

    /// Render the single line without writing it.
    pub fn format(&self) -> String {
        let mut line = format!(
            "{DEVICE_LOST_TAG} at {}: hr={}",
            self.site,
            hr_text(self.hr)
        );
        if let Some(reason) = self.removed_reason {
            line.push_str(" | GetDeviceRemovedReason=");
            line.push_str(&hr_text(reason));
        }
        if let Some(dred) = self.dred {
            let dred_line = dred.to_line();
            if !dred_line.is_empty() {
                line.push_str(" | ");
                line.push_str(&dred_line);
            }
        }
        for message in self.messages {
            let description = text::one_line(&message.description, VALIDATION_DESCRIPTION_BYTES);
            line.push_str(&format!(" | msg[{}]({description})", message.index));
        }
        if self.include_validation_recent {
            let recent = validation::recent_text();
            if !recent.is_empty() {
                line.push_str(" | validation-recent: ");
                line.push_str(&recent);
            }
        }
        line
    }

    /// Render, write the line to the main sink **immediately** (cap-exempt, flushed) and
    /// return it so the JNI boundary can append the same text to its error string.
    pub fn report(&self) -> String {
        let line = self.format();
        crate::sink::write_main_forced(&line);
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_lost_line_matches_the_oracle_format() {
        let summary = DredSummary {
            breadcrumbs: vec![Breadcrumb {
                command_list: Some("gbuffer".to_owned()),
                queue: Some("main".to_owned()),
                ops: 100,
                done: 40,
                next_op: Some(("DISPATCH".to_owned(), 16)),
            }],
            total_nodes: Some(2),
            page_fault: Some(PageFault {
                va: 0x1234,
                existing: vec![AllocationNode {
                    allocation_type: 3,
                    name: Some("tlas".to_owned()),
                }],
                freed: vec![AllocationNode {
                    allocation_type: 2,
                    name: None,
                }],
            }),
        };
        let messages = [MessageSample {
            index: 12,
            description: "command list\nnot closed".to_owned(),
        }];
        let line = DeviceLostReport::new("mapBuffer", 0x887A_0005)
            .with_removed_reason(0x887A_0005)
            .with_dred(&summary)
            .with_messages(&messages)
            .without_validation_recent()
            .format();

        assert_eq!(
            line,
            "[dx12-device] DEVICE LOST at mapBuffer: hr=HRESULT 0x887A0005 | \
             GetDeviceRemovedReason=HRESULT 0x887A0005 | \
             dred[0] cmdlist=gbuffer queue=main ops=100 done=40 nextOp=DISPATCH(16) | \
             dredNodes=2(shown=1) | dred-pagefault=0x1234 | pf-existing[0] type=3 name=tlas | \
             pf-freed[0] type=2 | msg[12](command list not closed)"
        );
    }

    #[test]
    fn unnamed_breadcrumbs_and_truncation_follow_the_cap() {
        let breadcrumbs: Vec<Breadcrumb> = (0..MAX_BREADCRUMBS + 3)
            .map(|_| Breadcrumb {
                command_list: None,
                queue: Some(String::new()),
                ops: 1,
                done: 1,
                next_op: None,
            })
            .collect();
        let summary = DredSummary {
            breadcrumbs,
            total_nodes: Some(20),
            page_fault: None,
        };
        let line = summary.to_line();
        assert_eq!(line.matches("dred[").count(), MAX_BREADCRUMBS);
        assert!(line.contains("cmdlist=<unnamed> queue=<unnamed>"));
        assert!(line.contains("dredNodes=20(shown=12)"));
        assert!(!line.contains("nextOp="));
    }

    #[test]
    fn device_lost_hr_classification_matches_dxgi() {
        assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_REMOVED));
        assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_HUNG));
        assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_RESET));
        assert!(!is_device_lost_hr(0x8000_4005)); // E_ACCESSDENIED
        assert_eq!(hr_text(0x887A_0005), "HRESULT 0x887A0005");
        assert_eq!(hr_text(0), "HRESULT 0x00000000");
    }

    #[test]
    fn report_without_details_is_still_one_greppable_line() {
        let line = DeviceLostReport::new("endCommandList", 0x887A_0006)
            .without_validation_recent()
            .format();
        assert_eq!(
            line,
            "[dx12-device] DEVICE LOST at endCommandList: hr=HRESULT 0x887A0006"
        );
    }
}
