//! Ultimate Harness: a universal, plug-and-play agent harness.
//!
//! The harness wraps any model with durable sessions, layered memory, rules,
//! skills, hooks, deterministic play graphs, guarded tools, verification, and
//! observability. See `docs/ARCHITECTURE.md` for the layer map.

pub mod adopted;
pub mod agent;
pub mod audit;
pub mod bench;
pub mod builds;
pub mod campaign;
pub mod cli;
pub mod codemap;
pub mod company;
pub mod config;
pub mod context;
pub mod corrections;
pub mod credentials;
pub mod dashboard;
pub mod detect;
pub mod eval;
pub mod exec;
pub mod hooks;
pub mod http;
pub mod init;
pub mod learn;
pub mod mcp;
pub mod mcp_client;
pub mod memory;
pub mod mind;
pub mod mindmap;
pub mod orchestrator;
pub mod plays;
pub mod provider;
pub mod sandbox;
pub mod scout;
pub mod self_improve;
pub mod sites;
pub mod skills;
pub mod tasks;
pub mod testquality;
pub mod tools;
pub mod trust_ladder;
pub mod ui;
pub mod update;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
