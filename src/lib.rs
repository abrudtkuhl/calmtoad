//! The crawler as a library, so benchmarks and other binaries can drive the same engine the
//! window uses.

pub mod accessibility;
pub mod aeo;
pub mod ai_checks;
pub mod content;
pub mod crawl;
pub mod desktop_mcp;
pub mod desktop_mcp_adapter;
pub mod export;
pub mod extract;
pub mod indexability;
pub mod inventory;
pub mod links;
pub mod redirect_map;
pub mod render;
pub mod sitemap;
pub mod structured_data;
pub mod update;
pub mod url_list;
