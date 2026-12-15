//! The browser tab's own developer panels: what a script injected into the
//! page reports, kept per tab and shown in floating panels over the page.

pub(crate) mod console_panel;
pub(crate) mod devtools_copy;
pub(crate) mod devtools_panels;
pub(crate) mod devtools_protocol;
pub(crate) mod devtools_store;
pub(crate) mod devtools_ui;
pub(crate) mod floating_panel;
pub(crate) mod network_panel;
pub(crate) mod performance_panel;
pub(crate) mod response_view;
pub(crate) mod storage_panel;

#[cfg(test)]
mod devtools_tests;
