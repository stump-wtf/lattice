//! The lattice-shell crate: the binary, the OTLP receiver, the Engram
//! adapter and the evaluation service. Nothing here decides; every decision
//! is made in `lattice-decision-core` and called from here.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump-agent 12/26/2026 - Rewritten onto axum with a header timeout,
//!   a body limit, a JSON error envelope, a catch-panic layer and a signal
//!   driven shutdown, per the rust-patterns skill.
//! @joestump 01/01/2027 - Added the run-outcome hook with issue #26: the
//!   first producer of the task outcome marker, from Claude Code's Stop and
//!   SessionEnd events.
//! @joestump 01/01/2027 - Added `auth` with issue #39: scoped, namespaced
//!   tokens and the `Caller` every authenticated request resolves to.
pub mod auth;
pub mod config;
pub mod embedding;
pub mod engram;
pub mod error;
pub mod eval;
pub mod hook;
pub mod http;
pub mod otel;
pub mod store;
