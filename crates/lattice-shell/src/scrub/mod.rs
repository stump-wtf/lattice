//! The scrubber pipeline (ADR-0010). Scrubbers report findings, byte ranges
//! with a category, a confidence and their own name, or say they are
//! unavailable. None of them returns text. Lattice takes the union of every
//! finding and redacts once, as `[REDACTED:<category>]`; the union, the
//! redaction plan and the servable rule are decided in the core and proved
//! there.
//!
//! The pipeline is configuration: `[[scrub.pipeline]]` entries run in order,
//! each for the destinations in its `applies_to`. A scrubber with
//! `egress = "hosted"` sends content off the fleet, so before it runs, the
//! text is redacted with every finding reported so far: it only ever sees
//! what the scrubbers before it already cleaned.
//!
//! @joestump-agent 01/01/2027 - Added with issue #40: the `Scrubber` trait,
//!   the `kingfisher`, `presidio` and `http` adapters, the pipeline and its
//!   configuration. The `model` adapter waits for the model roles (ADR-0006)
//!   and is refused as an unknown kind until then.
//! @review-agent 01/02/2027 - Review of #52: `validate` refuses an endpoint
//!   reqwest cannot call (not a URL, or a scheme other than http and https),
//!   which until now passed `check-config` and left the scrubber
//!   `unavailable` on every call, and a name with a control character, which
//!   could break the `#` line `check-config` writes above the TOML. A
//!   scrubber's name is stamped trimmed.
//! @joestump-agent 01/02/2027 - A second review of #52 found that a hosted
//!   scrubber after one that did not answer was still called, with text the
//!   silent scrubber never cleaned, so an outage sent raw content off the
//!   fleet. It is now skipped and counts as unavailable. An endpoint's user,
//!   password and query string are printed as `***` by `check-config` and
//!   Debug.
//! @review-agent 01/02/2027 - Review of the new head: the adapters got the
//!   endpoint untrimmed, where `validate` accepts it padded. The line above
//!   is re-signed: it carried my name, but no second review of mine is on
//!   the pull request, and the change is the author's agent's.
pub mod http;
pub mod kingfisher;
pub mod presidio;

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use lattice_decision_core::scrub as core;
use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Error};

/// A boxed future, so one pipeline can hold scrubbers of different kinds.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How long a scrubber behind a network call may take before it counts as
/// unavailable.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Why a hosted scrubber was not called: a scrubber before it did not
/// answer, so the text it would be sent was not cleaned.
pub const NOT_CLEANED: &str = "not called: a scrubber before it did not answer";

/// Where scrubbed content is going.
// Governing: ADR-0010 (`applies_to` picks the destinations a scrubber guards)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    /// Before writing to the graph.
    Store,
    /// Before a memory or search result goes back to a caller.
    Serve,
    /// Before a hosted model sees it.
    Egress,
}

/// Whether a scrubber keeps content on the fleet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Egress {
    /// The scrubber runs on the fleet.
    #[default]
    Local,
    /// The scrubber sends what it reads off the fleet.
    Hosted,
}

/// The built-in adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Kingfisher's secret rules, in process. Live validation is off and
    /// cannot be turned on.
    Kingfisher,
    /// A Presidio analyzer over REST. Lattice does the redacting.
    Presidio,
    /// Any service speaking the one-call scrubber protocol.
    Http,
}

/// What a scrubber is told besides the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Context {
    /// The namespace the content belongs to (ADR-0009).
    pub namespace: String,
    /// The kind of source it came from, such as `run` or `file`.
    pub source: String,
    /// Where it is going.
    pub destination: Destination,
}

/// One finding: bytes `start..end` of the text the scrubber was given.
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub start: usize,
    pub end: usize,
    /// What was found, printed in the redaction marker.
    pub category: String,
    /// The scrubber's confidence, kept for calibration. Redaction ignores it.
    pub confidence: f64,
    /// The configured name of the scrubber that reported it. The pipeline
    /// sets it, so a scrubber cannot report under another's name.
    pub scrubber: String,
}

/// A scrubber's answer: findings, none included, or why it has none.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Findings(Vec<Finding>),
    Unavailable(String),
}

/// A scrubber says what to remove. It never rewrites text: one that could
/// would be able to drop or inject content.
// Governing: ADR-0010 (scrubbers report findings; Lattice redacts)
pub trait Scrubber: Send + Sync {
    fn scrub<'a>(&'a self, text: &'a str, context: &'a Context) -> BoxFuture<'a, Answer>;
}

/// The `[scrub]` section.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The scrubbers, in the order they run.
    pub pipeline: Vec<ScrubberSettings>,
}

/// One `[[scrub.pipeline]]` entry.
// Governing: ADR-0010 (the pipeline is configuration)
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrubberSettings {
    /// A unique name, stamped on every finding it reports.
    pub name: String,
    pub kind: Kind,
    /// The destinations it guards.
    pub applies_to: Vec<Destination>,
    /// Whether its `unavailable` withholds the content. Defaults to true.
    #[serde(default = "required_by_default")]
    pub required: bool,
    /// Whether it sends content off the fleet.
    #[serde(default)]
    pub egress: Egress,
    /// The service's URL, for `presidio` and `http`. A hosted scrubber's
    /// credential can only sit in it, so its user, password and query are
    /// printed as `***`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_endpoint"
    )]
    pub endpoint: Option<String>,
}

impl std::fmt::Debug for ScrubberSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrubberSettings")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("applies_to", &self.applies_to)
            .field("required", &self.required)
            .field("egress", &self.egress)
            .field("endpoint", &self.endpoint.as_deref().map(shown))
            .finish()
    }
}

/// An endpoint as `check-config` and Debug print it: a user, password or
/// query string shows as `***`, and text that is not a URL shows as `***`
/// alone (`validate` refuses it anyway).
fn shown(endpoint: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(endpoint.trim()) else {
        return "***".to_string();
    };
    if !url.username().is_empty() {
        let _ = url.set_username("***");
    }
    if url.password().is_some() {
        let _ = url.set_password(Some("***"));
    }
    if url.query().is_some() {
        url.set_query(Some("***"));
    }
    url.to_string()
}

fn serialize_endpoint<S: serde::Serializer>(
    endpoint: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    endpoint.as_deref().map(shown).serialize(serializer)
}

fn required_by_default() -> bool {
    true
}

impl Settings {
    /// Refuses a pipeline that cannot work: an unnamed or duplicated
    /// scrubber, one that guards nothing, an endpoint missing, misplaced or
    /// not an http or https URL, and a pipeline with no required scrubber for
    /// `serve`. An empty pipeline is accepted; the servable rule then
    /// withholds everything.
    // Governing: ADR-0010 (`check-config` refuses a pipeline that has no
    // required scrubber for `serve`)
    pub fn validate(&self) -> Result<(), Error> {
        let mut names = HashSet::new();
        for (index, scrubber) in self.pipeline.iter().enumerate() {
            let name = scrubber.name.trim();
            if name.is_empty() || name.chars().any(char::is_control) || !names.insert(name) {
                return Err(invalid(format!(
                    "scrubber {index} needs a non-empty name with no control characters, and names must be unique"
                )));
            }
            if scrubber.applies_to.is_empty() {
                return Err(invalid(format!(
                    "scrubber {name:?} applies to no destination"
                )));
            }
            let endpoint = scrubber
                .endpoint
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty());
            match scrubber.kind {
                Kind::Kingfisher if endpoint.is_some() => {
                    return Err(invalid(format!(
                        "scrubber {name:?} runs in process and takes no endpoint"
                    )));
                }
                Kind::Presidio | Kind::Http => {
                    let Some(endpoint) = endpoint else {
                        return Err(invalid(format!("scrubber {name:?} needs an endpoint")));
                    };
                    // An endpoint reqwest refuses leaves the scrubber `unavailable`
                    // on every call. That fails closed, but nothing shows it until
                    // content is due, so `check-config` catches it here instead.
                    match reqwest::Url::parse(endpoint) {
                        Ok(url) if matches!(url.scheme(), "http" | "https") => {}
                        Ok(url) => {
                            return Err(invalid(format!(
                                "scrubber {name:?} needs an http or https endpoint, not {:?}",
                                url.scheme()
                            )));
                        }
                        Err(_) => {
                            return Err(invalid(format!(
                                "scrubber {name:?} has an endpoint that is not a URL"
                            )));
                        }
                    }
                }
                Kind::Kingfisher => {}
            }
        }
        if !self.pipeline.is_empty()
            && !self.pipeline.iter().any(|scrubber| {
                scrubber.required && scrubber.applies_to.contains(&Destination::Serve)
            })
        {
            return Err(invalid(
                "the pipeline has no required scrubber for serve".to_string(),
            ));
        }
        Ok(())
    }

    /// The names of the scrubbers that send content off the fleet.
    // Governing: ADR-0010 (`check-config` lists every hosted scrubber)
    pub fn hosted(&self) -> Vec<&str> {
        self.pipeline
            .iter()
            .filter(|scrubber| scrubber.egress == Egress::Hosted)
            .map(|scrubber| scrubber.name.trim())
            .collect()
    }
}

fn invalid(message: String) -> Error {
    Error::Config {
        source: ConfigError::Invalid {
            setting: "scrub.pipeline",
            message,
        },
    }
}

/// One configured scrubber and the adapter behind it.
pub struct Stage {
    pub name: String,
    pub applies_to: Vec<Destination>,
    pub required: bool,
    pub egress: Egress,
    pub scrubber: Box<dyn Scrubber>,
}

/// What one scrubber said, for the destination the pipeline ran for.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub scrubber: String,
    pub required: bool,
    /// Why it had no answer, or `None` when it answered.
    pub unavailable: Option<String>,
}

/// The pipeline's result: the redacted text, every finding, and every
/// scrubber's verdict. A finding's range is in the text its scrubber was
/// given, which for a scrubber after a hosted one is already redacted.
#[derive(Debug, Clone, PartialEq)]
pub struct Scrubbed {
    pub text: String,
    pub findings: Vec<Finding>,
    pub verdicts: Vec<Verdict>,
}

impl Scrubbed {
    /// Whether the content may go where the pipeline ran for: the core's
    /// servable rule over these verdicts and the content's source.
    // Governing: ADR-0010, ADR-0006 (the core decides)
    pub fn servable(&self, source: core::Source, threshold_milli: u32) -> bool {
        let verdicts = self
            .verdicts
            .iter()
            .map(|verdict| core::Verdict {
                required: verdict.required,
                answered: verdict.unavailable.is_none(),
            })
            .collect();
        core::servable(&verdicts, source, threshold_milli)
    }
}

/// The configured scrubbers, in order.
pub struct Pipeline {
    stages: Vec<Stage>,
}

impl Pipeline {
    pub fn new(stages: Vec<Stage>) -> Self {
        Self { stages }
    }

    /// Builds the adapters a validated `[scrub]` section names.
    pub fn from_settings(settings: &Settings) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder().timeout(TIMEOUT).build()?;
        let stages = settings
            .pipeline
            .iter()
            .map(|entry| {
                // `validate` reads the endpoint trimmed, so the adapters get it
                // trimmed: reqwest refuses one padded with spaces.
                let endpoint = entry
                    .endpoint
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let scrubber: Box<dyn Scrubber> = match entry.kind {
                    Kind::Kingfisher => Box::new(kingfisher::Kingfisher::new()),
                    Kind::Presidio => Box::new(presidio::Presidio::new(client.clone(), endpoint)),
                    Kind::Http => Box::new(http::Http::new(client.clone(), endpoint)),
                };
                Stage {
                    name: entry.name.trim().to_string(),
                    applies_to: entry.applies_to.clone(),
                    required: entry.required,
                    egress: entry.egress,
                    scrubber,
                }
            })
            .collect();
        Ok(Self::new(stages))
    }

    /// Runs every scrubber that guards the context's destination, in order,
    /// and redacts the text once with the union of their findings. Before a
    /// hosted scrubber, the findings so far are applied, so it reads only
    /// redacted text. A hosted scrubber after one that did not answer, even
    /// an optional one, is not called and counts as unavailable: the text
    /// was never cleaned by every scrubber before it.
    // Governing: ADR-0010 (scrubbers run in order; a hosted scrubber only
    // ever sees text every local scrubber before it already redacted)
    pub async fn run(&self, text: &str, context: &Context) -> Scrubbed {
        let mut current = text.to_string();
        let mut pending: Vec<Finding> = Vec::new();
        let mut findings = Vec::new();
        let mut verdicts = Vec::new();
        // Whether every scrubber so far answered. One that did not has not
        // cleaned the text, so no hosted scrubber after it may read it.
        let mut cleaned = true;
        for stage in self
            .stages
            .iter()
            .filter(|stage| stage.applies_to.contains(&context.destination))
        {
            if stage.egress == Egress::Hosted && !cleaned {
                tracing::warn!(
                    scrubber = %stage.name,
                    required = stage.required,
                    "hosted scrubber skipped: a scrubber before it did not answer"
                );
                verdicts.push(Verdict {
                    scrubber: stage.name.clone(),
                    required: stage.required,
                    unavailable: Some(NOT_CLEANED.to_string()),
                });
                continue;
            }
            if stage.egress == Egress::Hosted && !pending.is_empty() {
                current = redact(&current, &pending);
                findings.append(&mut pending);
            }
            let unavailable = match stage.scrubber.scrub(&current, context).await {
                Answer::Findings(found) => {
                    pending.extend(found.into_iter().map(|finding| Finding {
                        scrubber: stage.name.clone(),
                        ..finding
                    }));
                    None
                }
                Answer::Unavailable(reason) => {
                    tracing::warn!(
                        scrubber = %stage.name,
                        required = stage.required,
                        "scrubber unavailable"
                    );
                    cleaned = false;
                    Some(reason)
                }
            };
            verdicts.push(Verdict {
                scrubber: stage.name.clone(),
                required: stage.required,
                unavailable,
            });
        }
        current = redact(&current, &pending);
        findings.append(&mut pending);
        Scrubbed {
            text: current,
            findings,
            verdicts,
        }
    }
}

/// Replaces every finding's bytes with `[REDACTED:<category>]`, one marker
/// per run of overlapping or adjacent findings. A range that splits a
/// character grows to the whole character, so the result is still UTF-8;
/// growing only ever removes more.
// Governing: ADR-0010 (Lattice takes the union of every finding and applies
// one redaction)
pub fn redact(text: &str, findings: &[Finding]) -> String {
    let ranges = findings
        .iter()
        .map(|finding| {
            let (start, end) = widen(text, finding.start, finding.end);
            core::Finding { start, end }
        })
        .collect();
    let parts = core::redact(&ranges, text.len());
    let mut out = String::with_capacity(text.len());
    for part in parts {
        let kept = if part.keep {
            text.get(part.start..part.end)
        } else {
            None
        };
        match kept {
            Some(kept) => out.push_str(kept),
            None => {
                let category = findings
                    .get(part.finding)
                    .filter(|_| !part.keep)
                    .map_or("unknown".to_string(), |finding| category(&finding.category));
                out.push_str("[REDACTED:");
                out.push_str(&category);
                out.push(']');
            }
        }
    }
    out
}

/// A finding's range cut to the text and grown to character boundaries. An
/// empty or inverted range stays empty.
fn widen(text: &str, start: usize, end: usize) -> (usize, usize) {
    let len = text.len();
    let end = end.min(len);
    if start >= end {
        return (start, start);
    }
    let start = (0..=start)
        .rev()
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(0);
    let end = (end..=len)
        .find(|&index| text.is_char_boundary(index))
        .unwrap_or(len);
    (start, end)
}

/// A category as the marker prints it: letters, digits and `-_.:` only, at
/// most 64 of them, so a scrubber cannot write past its marker.
fn category(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        .take(64)
        .collect();
    if clean.is_empty() {
        "unknown".to_string()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(start: usize, end: usize, category: &str) -> Finding {
        Finding {
            start,
            end,
            category: category.to_string(),
            confidence: 1.0,
            scrubber: "test".to_string(),
        }
    }

    fn entry(
        name: &str,
        kind: Kind,
        applies_to: &[Destination],
        required: bool,
    ) -> ScrubberSettings {
        ScrubberSettings {
            name: name.to_string(),
            kind,
            applies_to: applies_to.to_vec(),
            required,
            egress: Egress::Local,
            endpoint: match kind {
                Kind::Kingfisher => None,
                Kind::Presidio | Kind::Http => Some("http://127.0.0.1:1".to_string()),
            },
        }
    }

    #[test]
    fn redaction_replaces_every_finding_once() {
        let text = "user alice token abc123 done";
        let got = redact(text, &[finding(5, 10, "name"), finding(17, 23, "secret")]);
        assert_eq!(got, "user [REDACTED:name] token [REDACTED:secret] done");
    }

    #[test]
    fn overlapping_findings_become_one_marker() {
        let text = "0123456789";
        let got = redact(text, &[finding(2, 6, "a"), finding(4, 8, "b")]);
        assert_eq!(got, "01[REDACTED:a]89");
    }

    #[test]
    fn with_no_findings_the_text_is_unchanged() {
        assert_eq!(redact("héllo", &[]), "héllo");
        assert_eq!(redact("", &[finding(0, 4, "x")]), "");
    }

    #[test]
    fn a_range_past_the_end_stops_at_the_end() {
        assert_eq!(redact("abc", &[finding(1, 99, "x")]), "a[REDACTED:x]");
    }

    #[test]
    fn an_empty_or_inverted_range_removes_nothing() {
        assert_eq!(
            redact("abc", &[finding(2, 2, "x"), finding(2, 1, "y")]),
            "abc"
        );
    }

    #[test]
    fn a_range_inside_a_character_takes_the_whole_character() {
        // "é" is bytes 1..3; a range over its second byte takes both.
        let got = redact("aéb", &[finding(2, 3, "x")]);
        assert_eq!(got, "a[REDACTED:x]b");
    }

    #[test]
    fn a_category_cannot_break_out_of_its_marker() {
        let got = redact("abc", &[finding(0, 3, "x] injected [y")]);
        assert_eq!(got, "[REDACTED:xinjectedy]");
        assert_eq!(redact("abc", &[finding(0, 3, "]]")]), "[REDACTED:unknown]");
    }

    #[test]
    fn a_pipeline_without_a_required_serve_scrubber_is_refused() {
        let settings = Settings {
            pipeline: vec![
                entry("secrets", Kind::Kingfisher, &[Destination::Store], true),
                entry("pii", Kind::Http, &[Destination::Serve], false),
            ],
        };
        let error = format!("{:?}", settings.validate().unwrap_err());
        assert!(error.contains("no required scrubber for serve"), "{error}");
    }

    #[test]
    fn an_empty_pipeline_and_a_serve_guarded_one_are_valid() {
        assert!(Settings::default().validate().is_ok());
        let settings = Settings {
            pipeline: vec![entry(
                "secrets",
                Kind::Kingfisher,
                &[Destination::Store, Destination::Serve],
                true,
            )],
        };
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn names_destinations_and_endpoints_are_checked() {
        let serve = entry("secrets", Kind::Kingfisher, &[Destination::Serve], true);
        for (case, bad) in [
            (
                "blank name",
                entry(" ", Kind::Kingfisher, &[Destination::Serve], true),
            ),
            (
                "name with a control character",
                entry("bad\nname", Kind::Kingfisher, &[Destination::Serve], true),
            ),
            ("duplicate name", serve.clone()),
            ("no destination", entry("x", Kind::Kingfisher, &[], true)),
            (
                "http without an endpoint",
                ScrubberSettings {
                    endpoint: None,
                    ..entry("x", Kind::Http, &[Destination::Egress], true)
                },
            ),
            (
                "endpoint that is not a URL",
                ScrubberSettings {
                    endpoint: Some("not a url".to_string()),
                    ..entry("x", Kind::Http, &[Destination::Egress], true)
                },
            ),
            (
                "endpoint whose scheme is not http",
                ScrubberSettings {
                    endpoint: Some("localhost:3000".to_string()),
                    ..entry("x", Kind::Presidio, &[Destination::Egress], true)
                },
            ),
            (
                "kingfisher with an endpoint",
                ScrubberSettings {
                    endpoint: Some("http://x".to_string()),
                    ..entry("x", Kind::Kingfisher, &[Destination::Egress], true)
                },
            ),
        ] {
            let settings = Settings {
                pipeline: vec![serve.clone(), bad],
            };
            let error = settings.validate().unwrap_err();
            assert!(matches!(error, Error::Config { .. }), "{case}: {error:?}");
        }
    }

    #[test]
    fn a_url_endpoint_is_accepted_and_names_are_stamped_trimmed() {
        let settings = Settings {
            pipeline: vec![
                entry(" secrets ", Kind::Kingfisher, &[Destination::Serve], true),
                ScrubberSettings {
                    endpoint: Some(" http://127.0.0.1:9 ".to_string()),
                    ..entry("pii", Kind::Http, &[Destination::Egress], false)
                },
            ],
        };
        settings.validate().unwrap();
        let pipeline = Pipeline::from_settings(&settings).unwrap();
        let names: Vec<&str> = pipeline.stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["secrets", "pii"]);
    }

    #[test]
    fn an_endpoint_credential_is_never_printed() {
        let settings = Settings {
            pipeline: vec![
                entry("secrets", Kind::Kingfisher, &[Destination::Serve], true),
                ScrubberSettings {
                    endpoint: Some(
                        "https://svc:hunter2@phi.example/v1/scrub?key=sk-live-9".to_string(),
                    ),
                    ..entry("medical", Kind::Http, &[Destination::Egress], false)
                },
            ],
        };
        let debug = format!("{settings:?}");
        let toml = toml::to_string(&settings).unwrap();
        for printed in [&debug, &toml] {
            assert!(!printed.contains("hunter2"), "{printed}");
            assert!(!printed.contains("sk-live-9"), "{printed}");
            assert!(!printed.contains("svc"), "{printed}");
            assert!(printed.contains("phi.example/v1/scrub"), "{printed}");
        }
        // A plain endpoint prints as it is.
        assert_eq!(
            shown("http://127.0.0.1:9/scrub"),
            "http://127.0.0.1:9/scrub"
        );
        assert_eq!(shown("not a url"), "***");
    }

    #[test]
    fn hosted_lists_only_hosted_scrubbers() {
        let mut medical = entry("medical", Kind::Http, &[Destination::Egress], false);
        medical.egress = Egress::Hosted;
        let settings = Settings {
            pipeline: vec![
                entry("secrets", Kind::Kingfisher, &[Destination::Serve], true),
                medical,
            ],
        };
        assert_eq!(settings.hosted(), vec!["medical"]);
    }

    #[test]
    fn the_pipeline_section_reads_from_toml_with_its_defaults() {
        let text = r#"
[[pipeline]]
name = "secrets"
kind = "kingfisher"
applies_to = ["store", "serve", "egress"]

[[pipeline]]
name = "medical"
kind = "http"
endpoint = "https://phi-scrub.internal/v1/scrub"
egress = "hosted"
required = false
applies_to = ["egress"]
"#;
        let settings: Settings = toml::from_str(text).unwrap();
        assert!(settings.pipeline[0].required, "required defaults to true");
        assert_eq!(settings.pipeline[0].egress, Egress::Local);
        assert_eq!(settings.pipeline[1].egress, Egress::Hosted);
        assert!(!settings.pipeline[1].required);
        assert!(settings.validate().is_ok());
        let model = "[[pipeline]]\nname = \"m\"\nkind = \"model\"\napplies_to = [\"serve\"]\n";
        assert!(
            toml::from_str::<Settings>(model).is_err(),
            "model waits for model roles"
        );
    }
}
