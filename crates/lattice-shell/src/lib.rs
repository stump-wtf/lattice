//! The lattice-shell crate: the binary, the OTLP receiver, the Engram
//! adapter and the evaluation service. Nothing here decides; every decision
//! is made in `lattice-decision-core` and called from here.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Rewritten onto axum with a header timeout,
//!   a body limit, a JSON error envelope, a catch-panic layer and a signal
//!   driven shutdown, per the rust-patterns skill.
pub mod config;
pub mod embedding;
pub mod engram;
pub mod error;
pub mod eval;
pub mod http;
pub mod otel;
pub mod store;
