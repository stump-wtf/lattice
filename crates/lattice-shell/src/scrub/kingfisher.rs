//! The `kingfisher` adapter: MongoDB Kingfisher's built-in secret rules,
//! through the `kingfisher-scanner` crate, in process.
//!
//! Live validation is off and cannot be turned on: the crate is built
//! without its `validation` feature, and no setting reaches it. A telemetry
//! sink never sends a credential it found to the provider to check it
//! (ADR-0006).
//!
//! Compiling the rule set takes tens of seconds, so it happens once, on a
//! blocking thread, the first time the scrubber runs; scanning is CPU-bound
//! and runs there too.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40.
use std::sync::Arc;

use kingfisher_scanner::{Confidence, RulesDatabase, Scanner, ScannerConfig, get_builtin_rules};
use tokio::sync::OnceCell;

use super::{Answer, BoxFuture, Context, Finding, Scrubber};

/// Kingfisher's rules, compiled on first use.
// Governing: ADR-0010 (`kingfisher`: in process, live validation off)
#[derive(Default)]
pub struct Kingfisher {
    scanner: OnceCell<Result<Arc<Scanner>, String>>,
}

impl Kingfisher {
    pub fn new() -> Self {
        Self::default()
    }

    async fn scanner(&self) -> Result<Arc<Scanner>, String> {
        self.scanner
            .get_or_init(|| async {
                tokio::task::spawn_blocking(compile)
                    .await
                    .unwrap_or_else(|_| Err("the rule compiler stopped".to_string()))
            })
            .await
            .clone()
    }
}

/// Compiles the built-in rules at Kingfisher's default confidence.
fn compile() -> Result<Arc<Scanner>, String> {
    let rules = get_builtin_rules(None).map_err(|_| "the built-in rules did not load")?;
    let database =
        RulesDatabase::from_rule_collection(rules).map_err(|_| "the rules did not compile")?;
    // The finding's copy of the secret is replaced; the range is all we use.
    let config = ScannerConfig {
        redact_secrets: true,
        ..ScannerConfig::default()
    };
    Ok(Arc::new(Scanner::with_config(Arc::new(database), config)))
}

impl Scrubber for Kingfisher {
    fn scrub<'a>(&'a self, text: &'a str, _context: &'a Context) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let scanner = match self.scanner().await {
                Ok(scanner) => scanner,
                Err(reason) => return Answer::Unavailable(reason),
            };
            let owned = text.to_string();
            let scanned =
                tokio::task::spawn_blocking(move || scanner.scan_bytes(owned.as_bytes())).await;
            match scanned {
                Ok(Ok(found)) => Answer::Findings(
                    found
                        .into_iter()
                        .map(|finding| Finding {
                            start: finding.location.start_offset,
                            end: finding.location.end_offset,
                            category: finding.rule_id.clone(),
                            confidence: confidence(finding.confidence),
                            scrubber: String::new(),
                        })
                        .collect(),
                ),
                Ok(Err(_)) => Answer::Unavailable("the scan failed".to_string()),
                Err(_) => Answer::Unavailable("the scan stopped".to_string()),
            }
        })
    }
}

/// Kingfisher's confidence levels as a number, for calibration only.
fn confidence(level: Confidence) -> f64 {
    match level {
        Confidence::Low => 0.3,
        Confidence::Medium => 0.6,
        Confidence::High => 0.9,
    }
}
