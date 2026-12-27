//! What Zode keeps for the user's terminal agents beside their sessions:
//! accounts, MCP servers, skills, token statistics, automations and the ledger
//! of agents started by other agents.
//!
//! Rules and files only. Nothing here draws, starts a process on its own or
//! rewrites an agent CLI's own configuration.

pub mod accounts;
pub mod automations;
pub mod mcp_catalog;
pub mod mcp_import;
pub mod mcp_servers;
pub mod orchestration;
pub mod pricing;
pub mod separate_accounts;
pub mod skills;
pub mod store;
pub mod token_stats;
pub mod usage_limits;
