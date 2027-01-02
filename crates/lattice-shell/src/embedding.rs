//! The embedding provider: Engram 0.3.2's `ai.text.embed`, in-process.
//!
//! The pinned `engram` (v0.3.2) installs embedders on the `Options` an open
//! takes, and every statement — from this process or over Bolt — can then
//! call `ai.text.embed(text, '<name>')`. Two backends are wired here:
//! the built-in model, a directory of model files named by
//! `embedding.model`, is the real choice; and when no directory is set the
//! hash embedder Engram itself ships for tests answers instead, so runs are
//! embedded with no network endpoint, no download, and no model files.
//! The LiteLLM endpoint, its breaker, and its startup probe are gone: the
//! call never leaves the engine, so there is nothing to trip or probe.
//!
//! The text embedded is run metadata only (model, harness, span names,
//! error type), never content, and it is folded by `write_trace` into
//! `r.search_text`, which the statement reads back from the node itself.
//!
//! @joestump 12/28/2026 - Added with issue #6: the provider behind LiteLLM,
//!   a timeout and a breaker, so an endpoint that is down never hangs ingest.
//! @joestump 1/1/2027 - Issue #31: the endpoint, the breaker, and the probe
//!   are gone; Engram 0.3.2 embeds in-process through `ai.text.embed`.
use std::path::Path;

use engram::Options;

/// The name `ai.text.embed` is called with when no model directory is set:
/// the hash embedder, in-process and deterministic. Engram refuses any
/// custom embedder named `builtin`, so the two names cannot collide.
pub const EMBEDDER_NAME: &str = "lattice";
/// The name Engram gives the built-in model `Options::embed_builtin`
/// installs. Reserved by Engram for exactly that model.
pub const BUILTIN_EMBEDDER_NAME: &str = "builtin";
/// The hash embedder's dimension. The built-in granite models are 384
/// dimensions too, so a directory swapped in later keeps the index usable.
pub const HASH_DIMENSIONS: usize = 384;

/// Installs the embedding backend the configuration asks for on `options`,
/// and answers the name `ai.text.embed` statements should call. A model
/// directory installs the built-in model as `builtin`; no directory
/// installs Engram's hash embedder as `lattice`, which needs no network,
/// no download, and no files.
pub fn install(
    options: Options,
    model: Option<&Path>,
) -> Result<(Options, &'static str), engram::Error> {
    match model {
        Some(dir) => Ok((options.embed_builtin(dir)?, BUILTIN_EMBEDDER_NAME)),
        None => Ok((
            options.embedder(
                EMBEDDER_NAME,
                std::sync::Arc::new(engram::embed::HashEmbedder::new(HASH_DIMENSIONS)),
            )?,
            EMBEDDER_NAME,
        )),
    }
}

/// The statement that puts a vector on one run: the run's own folded text,
/// embedded by the backend `embedder` names, as the `embedding` property
/// the `run_embedding` index covers. `embedder` is one of the two names
/// this module installs, never configuration text, so it goes into the
/// statement as it is. The caller decides whether the run is worth a call —
/// a vectorless run, or one whose text changed since it was embedded — so
/// the statement itself always writes.
pub fn embed_run_statement(embedder: &str) -> String {
    format!(
        "MATCH (r:Run {{trace_id: $trace}}) \
         SET r.embedding = ai.text.embed(r.search_text, '{embedder}')"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point of the swap: a run is embedded with no network
    /// endpoint anywhere. The default configuration — no model directory —
    /// opens a database whose `ai.text.embed` answers in-process.
    #[test]
    fn embeddings_are_produced_without_a_network_endpoint() -> Result<(), engram::Error> {
        let (options, name) = install(engram::Options::in_memory(), None)?;
        assert_eq!(name, EMBEDDER_NAME);
        let store = engram::Database::open(options)?;
        let mut session = store.session()?;
        session.run(
            "CREATE (:Run {trace_id: 't', search_text: 'model a harness b'})",
            (),
        )?;
        session
            .run(
                &embed_run_statement(name),
                [("trace", engram::Param::from("t"))],
            )?
            .summary();
        let mut rows = session.run(
            "MATCH (r:Run {trace_id: 't'}) RETURN vector_dimension_count(r.embedding), r.embedding IS NOT NULL",
            (),
        )?;
        let mut seen = 0;
        for row in rows.by_ref() {
            let row = row?;
            seen += 1;
            assert_eq!(row.get(0).map(|v| v.to_string()).as_deref(), Some("384"));
            assert_eq!(row.get(1).map(|v| v.to_string()).as_deref(), Some("true"));
        }
        assert_eq!(seen, 1);
        store.close()?;
        Ok(())
    }

    /// The statement names the backend the install answered, and always
    /// writes: the caller's hash decides whether a run needs embedding.
    #[test]
    fn the_statement_names_the_installed_backend() {
        let statement = embed_run_statement(BUILTIN_EMBEDDER_NAME);
        assert!(statement.contains("ai.text.embed(r.search_text, 'builtin')"));
        assert!(!statement.contains("WHERE r.embedding IS NULL"));
    }
}
