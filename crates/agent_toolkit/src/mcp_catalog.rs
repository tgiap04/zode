//! Well-known remote MCP servers, to be added without looking up an address.

use std::collections::BTreeMap;

use crate::mcp_servers::{McpServer, McpTransport};

pub struct CatalogEntry {
    /// What the server is called in the list.
    pub name: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub url: &'static str,
}

/// The makers' own servers, which are used by signing in or by nobody in
/// particular. Not those that take a key, or that let in only the clients their
/// maker has approved, such as Vercel's and Figma's.
pub const CATALOG: [CatalogEntry; 10] = [
    CatalogEntry {
        name: "atlassian",
        title: "Atlassian",
        about: "Jira issues and Confluence pages",
        url: "https://mcp.atlassian.com/v2/mcp",
    },
    CatalogEntry {
        name: "cloudflare",
        title: "Cloudflare",
        about: "Workers, DNS and the rest of an account",
        url: "https://mcp.cloudflare.com/mcp",
    },
    CatalogEntry {
        name: "context7",
        title: "Context7",
        about: "Current docs and examples for code libraries, without signing in",
        url: "https://mcp.context7.com/mcp",
    },
    CatalogEntry {
        name: "linear",
        title: "Linear",
        about: "Issues and projects",
        url: "https://mcp.linear.app/mcp",
    },
    CatalogEntry {
        name: "neon",
        title: "Neon",
        about: "Postgres branches and the SQL to run on them",
        url: "https://mcp.neon.tech/mcp",
    },
    CatalogEntry {
        name: "notion",
        title: "Notion",
        about: "Pages to search, read and edit",
        url: "https://mcp.notion.com/mcp",
    },
    CatalogEntry {
        name: "posthog",
        title: "PostHog",
        about: "Product analytics and feature flags",
        url: "https://mcp.posthog.com/mcp",
    },
    CatalogEntry {
        name: "sentry",
        title: "Sentry",
        about: "Errors and the events behind them",
        url: "https://mcp.sentry.dev/mcp",
    },
    CatalogEntry {
        name: "stripe",
        title: "Stripe",
        about: "Payments, customers and subscriptions",
        url: "https://mcp.stripe.com",
    },
    CatalogEntry {
        name: "supabase",
        title: "Supabase",
        about: "Databases and projects",
        url: "https://mcp.supabase.com/mcp",
    },
];

impl CatalogEntry {
    pub fn server(&self) -> McpServer {
        McpServer {
            name: self.name.to_string(),
            enabled: true,
            disabled_agents: Default::default(),
            signed_in: false,
            transport: McpTransport::Http {
                url: self.url.to_string(),
                headers: BTreeMap::new(),
            },
            name_is_derived: false,
        }
    }

    /// Whether `servers` has it, under whatever name.
    pub fn is_in(&self, servers: &[McpServer]) -> bool {
        let address = |url: &str| url.trim_end_matches('/').to_string();
        servers.iter().any(|server| match &server.transport {
            McpTransport::Http { url, .. } => address(url) == address(self.url),
            McpTransport::Stdio { .. } | McpTransport::Sse { .. } => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_servers;

    #[test]
    fn every_entry_is_a_server_of_its_own_over_https() {
        let mut servers = Vec::new();
        for entry in &CATALOG {
            assert!(!entry.is_in(&servers), "{}", entry.name);
            let server = entry.server();
            assert!(mcp_servers::is_name(&server.name));
            assert!(server.sign_in_address().unwrap().starts_with("https://"));
            servers.push(server);
            assert!(entry.is_in(&servers));
        }
        servers.dedup_by_key(|server| server.name.clone());
        assert_eq!(servers.len(), CATALOG.len());
    }
}
