//! Model roles (ADR-0006): a model per job, configured as `[models.<role>]`
//! with the kind of answer it gives, and one client per kind.
//!
//! A role is a job (`scrub`, `security`, `judge`, `extract`, `embedding`); a
//! kind is the shape of the answer (`embedding`, `guard`, `typed-decision`,
//! `generative`), which tells the shell how to call and parse it. Every
//! client speaks OpenAI-shaped HTTP and no vendor SDK, with the embedding
//! client's timeout and breaker. A call that times out, meets an open
//! breaker or gets an answer that does not parse returns a [`NoAnswer`],
//! never a default verdict: the caller decides what "no answer" means, and
//! for scrubbing it means "not clean".
//!
//! `[embedding]` is the older spelling of `[models.embedding]` and keeps
//! working: [`alias_embedding`] copies `[models.embedding]` into it, so the
//! embedding client and everything that reads `config.embedding` are
//! unchanged.
//!
//! @joestump 01/01/2027 - Added with issue #41: `[models.<role>]` with kinds
//!   and egress, the guard, generative and typed-decision clients, the
//!   `extract` role's fixed schema, and the hosted-egress list
//!   `check-config` prints.
//! @review-agent 01/01/2027 - Review of #48: [`alias_embedding`] merges
//!   field by field, because replacing `[embedding]` wholesale dropped a key
//!   kept in `LATTICE_EMBEDDING__API_KEY` without a word.
pub mod decision;
pub mod extract;
pub mod generative;
pub mod guard;
pub mod schema;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{ENV_PREFIX, Embedding};
use crate::embedding::Breaker;
use crate::error::{ConfigError, Error};

/// The timeout a role gets when it names none, the embedding client's.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 10;

/// A job a model does. Unknown roles are refused at startup.
// Governing: ADR-0006 "a model per role, configured by role and kind"
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// A vector for search.
    Embedding,
    /// What in this content must be removed.
    Scrub,
    /// Is this trace a security issue.
    Security,
    /// Did this run do its task well.
    Judge,
    /// Which entities, relations and memories this content states
    /// (ADR-0008).
    Extract,
}

impl Role {
    /// Every role, in the order they are listed.
    pub const ALL: [Role; 5] = [
        Role::Embedding,
        Role::Scrub,
        Role::Security,
        Role::Judge,
        Role::Extract,
    ];

    /// The role's name, as the config spells it.
    pub fn name(self) -> &'static str {
        match self {
            Role::Embedding => "embedding",
            Role::Scrub => "scrub",
            Role::Security => "security",
            Role::Judge => "judge",
            Role::Extract => "extract",
        }
    }

    /// The setting an error about this role names.
    pub fn setting(self) -> &'static str {
        match self {
            Role::Embedding => "models.embedding",
            Role::Scrub => "models.scrub",
            Role::Security => "models.security",
            Role::Judge => "models.judge",
            Role::Extract => "models.extract",
        }
    }

    /// The kinds that can do this role, per ADR-0006's table.
    // Governing: ADR-0006 "Role | Question | Kind" table
    pub fn accepts(self, kind: Kind) -> bool {
        matches!(
            (self, kind),
            (Role::Embedding, Kind::Embedding)
                | (Role::Scrub, Kind::Guard | Kind::Generative)
                | (Role::Security, Kind::TypedDecision | Kind::Guard)
                | (Role::Judge, Kind::Generative | Kind::TypedDecision)
                | (Role::Extract, Kind::Generative)
        )
    }
}

/// The shape of a model's answer, which decides how it is called and parsed.
// Governing: ADR-0006 "Kind | Call shape" table
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// OpenAI embeddings.
    Embedding,
    /// An instruction, one yes/no query and a document.
    Guard,
    /// State plus typed questions, typed answers with probabilities back.
    TypedDecision,
    /// A chat completion with a JSON schema, JSON back.
    Generative,
}

impl Kind {
    /// The kind's name, as the config spells it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Embedding => "embedding",
            Kind::Guard => "guard",
            Kind::TypedDecision => "typed-decision",
            Kind::Generative => "generative",
        }
    }
}

impl std::str::FromStr for Kind {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "embedding" => Ok(Self::Embedding),
            "guard" => Ok(Self::Guard),
            "typed-decision" => Ok(Self::TypedDecision),
            "generative" => Ok(Self::Generative),
            _ => Err("expected embedding, guard, typed-decision or generative"),
        }
    }
}

/// Where the content a role receives goes.
// Governing: ADR-0006 "A role with egress = hosted receives content only after step 1"
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Egress {
    /// The model runs on the fleet; content stays on it.
    Local,
    /// The model is a hosted service; content leaves the fleet.
    Hosted,
}

impl std::str::FromStr for Egress {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "local" => Ok(Self::Local),
            "hosted" => Ok(Self::Hosted),
            _ => Err("expected local or hosted"),
        }
    }
}

/// One `[models.<role>]` section. `kind`, `endpoint`, `model` and `egress`
/// are required: a role that sends content somewhere says where.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRole {
    /// The shape of the answer.
    pub kind: Kind,
    /// Base URL of an OpenAI-shaped API, e.g. `http://litellm:4000/v1`.
    pub endpoint: String,
    /// The model name the endpoint serves.
    pub model: String,
    /// Whether content sent to this role leaves the fleet.
    pub egress: Egress,
    /// The bearer token for the endpoint. Never printed.
    #[serde(default, serialize_with = "redact")]
    pub api_key: Option<String>,
    /// How long one request may take.
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

fn default_timeout() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
}

/// Writes the key's presence, never the key.
fn redact<S: serde::Serializer>(key: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
    key.as_ref().map(|_| "***").serialize(serializer)
}

impl std::fmt::Debug for ModelRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelRole")
            .field("kind", &self.kind)
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("egress", &self.egress)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

/// Every configured role. Most deployments set two or three.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Models(pub BTreeMap<Role, ModelRole>);

/// The fields one role's environment variables may set, before they are
/// merged over the file's section.
#[derive(Default)]
struct Partial {
    kind: Option<Kind>,
    endpoint: Option<String>,
    model: Option<String>,
    egress: Option<Egress>,
    api_key: Option<String>,
    timeout_seconds: Option<u64>,
}

impl Partial {
    fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.endpoint.is_none()
            && self.model.is_none()
            && self.egress.is_none()
            && self.api_key.is_none()
            && self.timeout_seconds.is_none()
    }
}

impl Models {
    /// The section for `role`, when it is configured.
    pub fn get(&self, role: Role) -> Option<&ModelRole> {
        self.0.get(&role)
    }

    /// Applies `LATTICE_MODELS__<ROLE>__<FIELD>` over the file's sections,
    /// treats a blank key as unset, and refuses a role that cannot be used.
    /// A role set only from the environment needs all four of `KIND`,
    /// `ENDPOINT`, `MODEL` and `EGRESS`.
    pub fn resolve(&mut self, env: &impl Fn(&str) -> Option<String>) -> Result<(), Error> {
        for role in Role::ALL {
            let partial = partial(env, role)?;
            if partial.is_empty() {
                continue;
            }
            let merged = match self.0.remove(&role) {
                Some(mut section) => {
                    if let Some(kind) = partial.kind {
                        section.kind = kind;
                    }
                    if let Some(endpoint) = partial.endpoint {
                        section.endpoint = endpoint;
                    }
                    if let Some(model) = partial.model {
                        section.model = model;
                    }
                    if let Some(egress) = partial.egress {
                        section.egress = egress;
                    }
                    if partial.api_key.is_some() {
                        section.api_key = partial.api_key;
                    }
                    if let Some(timeout) = partial.timeout_seconds {
                        section.timeout_seconds = timeout;
                    }
                    section
                }
                None => match partial {
                    Partial {
                        kind: Some(kind),
                        endpoint: Some(endpoint),
                        model: Some(model),
                        egress: Some(egress),
                        api_key,
                        timeout_seconds,
                    } => ModelRole {
                        kind,
                        endpoint,
                        model,
                        egress,
                        api_key,
                        timeout_seconds: timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS),
                    },
                    _ => {
                        return Err(invalid(
                            role,
                            "a role set from the environment needs KIND, ENDPOINT, MODEL and EGRESS",
                        ));
                    }
                },
            };
            self.0.insert(role, merged);
        }
        for section in self.0.values_mut() {
            section.api_key = section.api_key.take().filter(|key| !key.trim().is_empty());
        }
        self.validate()
    }

    /// Refuses a kind the role cannot use, a blank endpoint or model, and a
    /// zero timeout. The message names the setting, never a value.
    // Governing: ADR-0006 "Role | Question | Kind" table
    pub fn validate(&self) -> Result<(), Error> {
        for (role, section) in &self.0 {
            if !role.accepts(section.kind) {
                return Err(invalid(
                    *role,
                    &format!(
                        "the {} role cannot use a {} model",
                        role.name(),
                        section.kind.name()
                    ),
                ));
            }
            if section.endpoint.trim().is_empty() || section.model.trim().is_empty() {
                return Err(invalid(*role, "endpoint and model must not be blank"));
            }
            if section.timeout_seconds == 0 {
                return Err(invalid(*role, "timeout_seconds must be above zero"));
            }
        }
        Ok(())
    }

    /// The roles whose content leaves the fleet.
    // Governing: ADR-0006 "check-config prints which roles send content off the fleet"
    pub fn hosted(&self) -> Vec<Role> {
        self.0
            .iter()
            .filter(|(_, section)| section.egress == Egress::Hosted)
            .map(|(role, _)| *role)
            .collect()
    }

    /// The lines `check-config` appends when any role is hosted: TOML
    /// comments, so the output still parses.
    pub fn hosted_note(&self) -> Option<String> {
        let hosted = self.hosted();
        if hosted.is_empty() {
            return None;
        }
        let names: Vec<&str> = hosted.iter().map(|role| role.name()).collect();
        Some(format!(
            "# Roles with egress = \"hosted\" send content off the fleet: {}\n",
            names.join(", ")
        ))
    }
}

/// Reads one role's environment variables.
fn partial(env: &impl Fn(&str) -> Option<String>, role: Role) -> Result<Partial, Error> {
    let key = role.name().to_ascii_uppercase();
    Ok(Partial {
        kind: pick(env, &key, "KIND")?,
        endpoint: pick(env, &key, "ENDPOINT")?,
        model: pick(env, &key, "MODEL")?,
        egress: pick(env, &key, "EGRESS")?,
        api_key: pick(env, &key, "API_KEY")?,
        timeout_seconds: pick(env, &key, "TIMEOUT_SECONDS")?,
    })
}

/// One `LATTICE_MODELS__<ROLE>__<FIELD>` variable. An empty value is unset,
/// and a value that does not parse is named by variable, never echoed.
fn pick<T: std::str::FromStr>(
    env: &impl Fn(&str) -> Option<String>,
    role: &str,
    field: &str,
) -> Result<Option<T>, Error>
where
    T::Err: std::fmt::Display,
{
    let name = format!("{ENV_PREFIX}MODELS__{role}__{field}");
    match env(&name).filter(|text| !text.is_empty()) {
        Some(text) => text
            .parse()
            .map(Some)
            .map_err(|error: T::Err| Error::Config {
                source: ConfigError::Variable {
                    name,
                    message: error.to_string(),
                },
            }),
        None => Ok(None),
    }
}

fn invalid(role: Role, message: &str) -> Error {
    Error::Config {
        source: ConfigError::Invalid {
            setting: role.setting(),
            message: message.to_string(),
        },
    }
}

/// Makes `[models.embedding]` and `[embedding]` one setting: a
/// `[models.embedding]` section is copied into `embedding`, which the
/// embedding client reads. Field by field, a value set on one side only is
/// kept, and a value set on both sides to different things is refused,
/// because one of them would be silently ignored. An `[embedding]` key from
/// `LATTICE_EMBEDDING__API_KEY` therefore survives a move of the rest to
/// `[models.embedding]`.
pub fn alias_embedding(models: &Models, embedding: &mut Embedding) -> Result<(), Error> {
    let Some(section) = models.get(Role::Embedding) else {
        return Ok(());
    };
    let conflict = || {
        invalid(
            Role::Embedding,
            "set each embedding setting in one of [embedding] or [models.embedding], not both",
        )
    };
    let mut merged = embedding.clone();
    for (older, newer) in [
        (&mut merged.endpoint, Some(&section.endpoint)),
        (&mut merged.model, Some(&section.model)),
        (&mut merged.api_key, section.api_key.as_ref()),
    ] {
        match (older.as_ref(), newer) {
            (_, None) => {}
            (None, Some(value)) => *older = Some(value.clone()),
            (Some(a), Some(b)) if a == b => {}
            (Some(_), Some(_)) => return Err(conflict()),
        }
    }
    // `[embedding]` always carries a timeout, so only one it did not
    // default can conflict.
    let older_default = Embedding::default().timeout_seconds;
    if merged.timeout_seconds == older_default {
        merged.timeout_seconds = section.timeout_seconds;
    } else if merged.timeout_seconds != section.timeout_seconds {
        return Err(conflict());
    }
    *embedding = merged;
    Ok(())
}

/// Why a role gave no answer. None of these is a verdict: a caller that
/// needs one treats it as "not clean", "not safe" or "not known".
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum NoAnswer {
    /// The breaker is open: the endpoint failed `BREAKER_THRESHOLD` times in
    /// a row inside the last `BREAKER_WINDOW`. No request went out.
    #[error("the model endpoint is not answering, the breaker is open")]
    BreakerOpen,
    /// The endpoint did not answer within the configured timeout.
    #[error("the model endpoint did not answer within the configured timeout")]
    Timeout,
    /// The request could not be made.
    #[error("the model endpoint could not be reached: {0}")]
    Unreachable(String),
    /// A 5xx, or a 429 asking the caller to back off. Counts toward the
    /// breaker.
    #[error("the model endpoint answered {status}")]
    Status {
        /// The HTTP status code.
        status: u16,
    },
    /// A 4xx other than 429: a bad key or an unknown model. Does not count
    /// toward the breaker.
    #[error("the model endpoint rejected the request with {status}")]
    Rejected {
        /// The HTTP status code.
        status: u16,
    },
    /// The answer was not an OpenAI-shaped completion, or its content was
    /// not the shape the kind expects.
    #[error("the model answered something that does not parse: {0}")]
    Unparseable(String),
    /// The answer parsed but failed its schema. Nothing of it is returned.
    #[error("the model's answer failed its schema: {0}")]
    Schema(String),
    /// The request could not be formed from what the caller gave, so no
    /// call was made.
    #[error("the request is not usable: {0}")]
    Request(String),
}

/// Whether the failure speaks of the endpoint's health, as the embedding
/// client counts it: a timeout, a connection error, a 5xx or a 429.
fn counts_toward_breaker(error: &NoAnswer) -> bool {
    match error {
        NoAnswer::Timeout | NoAnswer::Unreachable(_) => true,
        NoAnswer::Status { status } => *status == 429 || *status >= 500,
        _ => false,
    }
}

impl From<reqwest::Error> for NoAnswer {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else {
            Self::Unreachable(error.without_url().to_string())
        }
    }
}

/// A role's client could not be built from its section.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The section names a kind this client does not speak.
    #[error("the {role} role is configured as {got}, this client needs {want}")]
    WrongKind {
        /// The role's name.
        role: &'static str,
        /// The kind the client speaks.
        want: &'static str,
        /// The kind the section names.
        got: &'static str,
    },
    /// A zero timeout, or an HTTP client that could not be built.
    #[error("the {role} role's configuration is not usable: {message}")]
    Config {
        /// The role's name.
        role: &'static str,
        /// What is wrong.
        message: String,
    },
}

/// What one chat completion answered: the message text, and the log
/// probability of its first token when the endpoint returned one.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    /// The assistant message's content.
    pub content: String,
    /// `logprobs.content[0].logprob`, when present.
    pub first_logprob: Option<f64>,
}

/// The OpenAI-shaped transport every non-embedding kind shares: one
/// `/chat/completions` route, a bearer key, a timeout and a breaker.
pub struct Client {
    role: Role,
    http: reqwest::Client,
    url: String,
    model: String,
    api_key: Option<String>,
    breaker: Mutex<Breaker>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("role", &self.role)
            .field("url", &self.url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .finish()
    }
}

/// The chat completion response, reduced to the fields that are read.
#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    #[serde(default)]
    logprobs: Option<Logprobs>,
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct Logprobs {
    #[serde(default)]
    content: Option<Vec<TokenLogprob>>,
}

#[derive(Deserialize)]
struct TokenLogprob {
    logprob: f64,
}

impl Client {
    /// The client for `role`'s section, refusing a kind other than `want`.
    pub fn new(role: Role, section: &ModelRole, want: Kind) -> Result<Self, ClientError> {
        if section.kind != want {
            return Err(ClientError::WrongKind {
                role: role.name(),
                want: want.name(),
                got: section.kind.name(),
            });
        }
        if section.timeout_seconds == 0 {
            return Err(ClientError::Config {
                role: role.name(),
                message: "timeout_seconds must be above zero".to_string(),
            });
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(section.timeout_seconds))
            .build()
            .map_err(|error| ClientError::Config {
                role: role.name(),
                message: error.without_url().to_string(),
            })?;
        let endpoint = section.endpoint.trim_end_matches('/');
        Ok(Self {
            role,
            http,
            url: format!("{endpoint}/chat/completions"),
            model: section.model.clone(),
            api_key: section.api_key.clone(),
            breaker: Mutex::new(Breaker::default()),
        })
    }

    /// The role this client serves.
    pub fn role(&self) -> Role {
        self.role
    }

    /// The model name it sends.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Sends one chat completion. `body` is everything but `model`, which
    /// is added here. The breaker is checked first and told the outcome
    /// after, exactly as the embedding client does it.
    pub async fn complete(
        &self,
        mut body: serde_json::Value,
        now: Duration,
    ) -> Result<Completion, NoAnswer> {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .check(now)
            .map_err(|_| NoAnswer::BreakerOpen)?;
        if let Some(object) = body.as_object_mut() {
            object.insert(
                "model".to_string(),
                serde_json::Value::String(self.model.clone()),
            );
        }
        let mut request = self.http.post(&self.url).json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let outcome = match request.send().await {
            Ok(answer) if answer.status().is_success() => match answer.bytes().await {
                Ok(bytes) => completion(&bytes),
                Err(error) => Err(error.into()),
            },
            Ok(answer) => match answer.status().as_u16() {
                status if (400..500).contains(&status) && status != 429 => {
                    Err(NoAnswer::Rejected { status })
                }
                status => Err(NoAnswer::Status { status }),
            },
            Err(error) => Err(error.into()),
        };
        let mut breaker = self
            .breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &outcome {
            Ok(_) => breaker.record_success(),
            Err(error) if counts_toward_breaker(error) => breaker.record_failure(now),
            Err(_) => breaker.record_request_error(),
        }
        outcome
    }

    /// The failures the breaker has counted in a row.
    pub fn failures(&self) -> u32 {
        self.breaker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .failures()
    }
}

/// Reads the first choice's message text and first-token log probability.
fn completion(bytes: &[u8]) -> Result<Completion, NoAnswer> {
    let response: ChatResponse = serde_json::from_slice(bytes).map_err(|error| {
        NoAnswer::Unparseable(format!("not a chat completion: {}", error.classify_name()))
    })?;
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| NoAnswer::Unparseable("no choice came back".to_string()))?;
    let content = choice
        .message
        .content
        .ok_or_else(|| NoAnswer::Unparseable("the message has no content".to_string()))?;
    let first_logprob = choice
        .logprobs
        .and_then(|logprobs| logprobs.content)
        .and_then(|tokens| tokens.into_iter().next())
        .map(|token| token.logprob);
    Ok(Completion {
        content,
        first_logprob,
    })
}

/// Names a serde_json error by its category, not its text, which may quote
/// the model's output.
trait ClassifyName {
    fn classify_name(&self) -> &'static str;
}

impl ClassifyName for serde_json::Error {
    fn classify_name(&self) -> &'static str {
        match self.classify() {
            serde_json::error::Category::Io => "an I/O error",
            serde_json::error::Category::Syntax => "a syntax error",
            serde_json::error::Category::Data => "the wrong shape",
            serde_json::error::Category::Eof => "it ended early",
        }
    }
}

/// Parses a message's content as JSON, naming the failure by category.
pub(crate) fn parse_json(content: &str) -> Result<serde_json::Value, NoAnswer> {
    serde_json::from_str(content).map_err(|error| {
        NoAnswer::Unparseable(format!(
            "the content is not JSON: {}",
            error.classify_name()
        ))
    })
}

#[cfg(test)]
pub(crate) mod fake {
    //! A local OpenAI-shaped chat completions endpoint for the kind tests.
    use std::sync::Arc;
    use std::time::Duration;

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    use super::{Egress, Kind, ModelRole};

    /// What the fake answers next.
    #[derive(Debug, Clone)]
    pub enum Reply {
        /// A completion whose message content is this text, with an optional
        /// first-token log probability.
        Content(String, Option<f64>),
        /// This status with an empty JSON body.
        Status(u16),
        /// A 200 whose body is this text, not a completion.
        Raw(String),
        /// Never answers within any test timeout.
        Stall,
    }

    /// One request the fake received.
    #[derive(Debug, Clone)]
    pub struct Seen {
        pub authorization: Option<String>,
        pub body: Value,
    }

    #[derive(Clone)]
    struct Shared {
        reply: Arc<Mutex<Reply>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    /// A running fake: its base URL, what it will answer, and what it saw.
    pub struct Fake {
        pub url: String,
        reply: Arc<Mutex<Reply>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    impl Fake {
        pub async fn answer(&self, reply: Reply) {
            *self.reply.lock().await = reply;
        }

        pub async fn seen(&self) -> Vec<Seen> {
            self.seen.lock().await.clone()
        }

        /// A section for this fake with the given kind.
        pub fn section(&self, kind: Kind) -> ModelRole {
            ModelRole {
                kind,
                endpoint: self.url.clone(),
                model: "fake-model".to_string(),
                egress: Egress::Local,
                api_key: Some("fake-key".to_string()),
                timeout_seconds: 1,
            }
        }
    }

    async fn handle(State(shared): State<Shared>, headers: HeaderMap, body: String) -> Response {
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        shared.seen.lock().await.push(Seen {
            authorization: headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            body,
        });
        let reply = shared.reply.lock().await.clone();
        match reply {
            Reply::Content(content, logprob) => {
                let logprobs =
                    logprob.map(|lp| json!({"content": [{"token": "x", "logprob": lp}]}));
                let body = json!({
                    "id": "fake",
                    "object": "chat.completion",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": content},
                        "logprobs": logprobs,
                        "finish_reason": "stop"
                    }]
                });
                (StatusCode::OK, axum::Json(body)).into_response()
            }
            Reply::Status(status) => (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                axum::Json(json!({})),
            )
                .into_response(),
            Reply::Raw(text) => (StatusCode::OK, text).into_response(),
            Reply::Stall => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                StatusCode::OK.into_response()
            }
        }
    }

    /// Starts a fake on port 0 answering `reply` to every request.
    pub async fn server(reply: Reply) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let shared = Shared {
            reply: Arc::new(Mutex::new(reply)),
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(handle))
            .with_state(shared.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Fake {
            url,
            reply: shared.reply,
            seen: shared.seen,
        }
    }

    /// A clock reading for the breaker.
    pub fn now() -> Duration {
        Duration::from_secs(1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Reply, now, server};
    use super::*;
    use crate::config::Config;
    use crate::embedding::BREAKER_WINDOW;
    use std::path::PathBuf;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// Writes `text` to a fresh config file and resolves it with `env`.
    fn resolve_file(
        name: &str,
        text: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, Error> {
        let dir =
            std::env::temp_dir().join(format!("lattice-models-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path: PathBuf = dir.join("models.toml");
        std::fs::write(&path, text).unwrap();
        let config = Config::resolve(Some(&path), env);
        std::fs::remove_dir_all(&dir).unwrap();
        config
    }

    const TWO_ROLES: &str = "\
[models.scrub]
kind = \"guard\"
endpoint = \"https://litellm.example/v1\"
model = \"shieldstral-1.0-3b\"
egress = \"local\"

[models.security]
kind = \"typed-decision\"
endpoint = \"https://api.typesafe.example/v1\"
model = \"jev\"
egress = \"hosted\"
api_key = \"sk-hosted-secret\"
timeout_seconds = 5
";

    fn setting(error: &Error) -> &'static str {
        match error {
            Error::Config {
                source: ConfigError::Invalid { setting, .. },
            } => setting,
            other => panic!("not an invalid setting: {other:?}"),
        }
    }

    #[test]
    fn no_roles_are_configured_by_default() {
        let config = Config::resolve(None, no_env).unwrap();
        assert!(config.models.0.is_empty());
        assert!(config.models.hosted_note().is_none());
    }

    #[test]
    fn a_file_configures_roles_with_kind_endpoint_model_and_egress() {
        let config = resolve_file("two", TWO_ROLES, no_env).unwrap();
        let scrub = config.models.get(Role::Scrub).unwrap();
        assert_eq!(scrub.kind, Kind::Guard);
        assert_eq!(scrub.model, "shieldstral-1.0-3b");
        assert_eq!(scrub.egress, Egress::Local);
        assert_eq!(scrub.timeout_seconds, DEFAULT_TIMEOUT_SECONDS);
        let security = config.models.get(Role::Security).unwrap();
        assert_eq!(security.kind, Kind::TypedDecision);
        assert_eq!(security.egress, Egress::Hosted);
        assert_eq!(security.timeout_seconds, 5);
        assert_eq!(config.models.hosted(), vec![Role::Security]);
    }

    #[test]
    fn the_resolved_roles_print_as_toml_without_the_key() {
        let config = resolve_file("print", TWO_ROLES, no_env).unwrap();
        let text = toml::to_string_pretty(&config).unwrap();
        assert!(!text.contains("sk-hosted-secret"), "{text}");
        assert!(!format!("{config:?}").contains("sk-hosted-secret"));
        let parsed: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(
            parsed["models"]["security"]["kind"].as_str(),
            Some("typed-decision")
        );
        assert_eq!(
            parsed["models"]["security"]["api_key"].as_str(),
            Some("***")
        );
    }

    #[test]
    fn the_hosted_note_names_every_hosted_role_as_a_toml_comment() {
        let config = resolve_file("note", TWO_ROLES, no_env).unwrap();
        let note = config.models.hosted_note().unwrap();
        assert!(note.starts_with('#'), "{note}");
        assert!(note.contains("security"), "{note}");
        assert!(!note.contains("scrub"), "{note}");
    }

    #[test]
    fn a_kind_the_role_cannot_use_is_refused() {
        for (role, kind) in [
            ("extract", "guard"),
            ("scrub", "typed-decision"),
            ("embedding", "generative"),
            ("judge", "guard"),
        ] {
            let text = format!(
                "[models.{role}]\nkind = \"{kind}\"\nendpoint = \"http://x/v1\"\nmodel = \"m\"\negress = \"local\"\n"
            );
            let error = resolve_file(role, &text, no_env).unwrap_err();
            assert_eq!(
                setting(&error),
                Role::ALL
                    .iter()
                    .find(|r| r.name() == role)
                    .unwrap()
                    .setting()
            );
        }
    }

    #[test]
    fn an_unknown_role_a_missing_egress_and_a_zero_timeout_are_refused() {
        let unknown = "[models.oracle]\nkind = \"guard\"\nendpoint = \"http://x/v1\"\nmodel = \"m\"\negress = \"local\"\n";
        assert!(resolve_file("unknown", unknown, no_env).is_err());
        let no_egress =
            "[models.scrub]\nkind = \"guard\"\nendpoint = \"http://x/v1\"\nmodel = \"m\"\n";
        assert!(resolve_file("egress", no_egress, no_env).is_err());
        let zero = "[models.scrub]\nkind = \"guard\"\nendpoint = \"http://x/v1\"\nmodel = \"m\"\negress = \"local\"\ntimeout_seconds = 0\n";
        let error = resolve_file("zero", zero, no_env).unwrap_err();
        assert_eq!(setting(&error), "models.scrub");
    }

    #[test]
    fn the_environment_sets_a_whole_role_or_overrides_one_field() {
        let env = |name: &str| match name {
            "LATTICE_MODELS__JUDGE__KIND" => Some("generative".to_string()),
            "LATTICE_MODELS__JUDGE__ENDPOINT" => Some("http://litellm:4000/v1".to_string()),
            "LATTICE_MODELS__JUDGE__MODEL" => Some("judge-model".to_string()),
            "LATTICE_MODELS__JUDGE__EGRESS" => Some("hosted".to_string()),
            "LATTICE_MODELS__SCRUB__MODEL" => Some("other-guard".to_string()),
            _ => None,
        };
        let config = resolve_file("env", TWO_ROLES, env).unwrap();
        let judge = config.models.get(Role::Judge).unwrap();
        assert_eq!(judge.kind, Kind::Generative);
        assert_eq!(judge.egress, Egress::Hosted);
        assert_eq!(judge.timeout_seconds, DEFAULT_TIMEOUT_SECONDS);
        assert_eq!(config.models.get(Role::Scrub).unwrap().model, "other-guard");
        assert_eq!(config.models.hosted(), vec![Role::Security, Role::Judge]);
    }

    #[test]
    fn a_role_set_only_in_part_from_the_environment_is_refused() {
        let env = |name: &str| match name {
            "LATTICE_MODELS__JUDGE__MODEL" => Some("judge-model".to_string()),
            _ => None,
        };
        let error = Config::resolve(None, env).unwrap_err();
        assert_eq!(setting(&error), "models.judge");
    }

    #[test]
    fn a_bad_kind_in_the_environment_is_named_and_not_echoed() {
        let env = |name: &str| match name {
            "LATTICE_MODELS__SCRUB__KIND" => Some("secret-bananas".to_string()),
            _ => None,
        };
        let error = Config::resolve(None, env).unwrap_err();
        let text = format!("{error:?}");
        assert!(!text.contains("secret-bananas"), "{text}");
        assert!(text.contains("LATTICE_MODELS__SCRUB__KIND"), "{text}");
    }

    #[test]
    fn models_embedding_is_an_alias_for_the_embedding_section() {
        let text = "[models.embedding]\nkind = \"embedding\"\nendpoint = \"http://litellm:4000/v1\"\nmodel = \"bge-m3\"\negress = \"local\"\ntimeout_seconds = 30\n";
        let config = resolve_file("alias", text, no_env).unwrap();
        assert_eq!(
            config.embedding.endpoint.as_deref(),
            Some("http://litellm:4000/v1")
        );
        assert_eq!(config.embedding.model.as_deref(), Some("bge-m3"));
        assert_eq!(config.embedding.timeout_seconds, 30);
    }

    #[test]
    fn the_older_embedding_section_keeps_working_alone() {
        let text = "[embedding]\nendpoint = \"http://litellm:4000/v1\"\nmodel = \"bge-m3\"\n";
        let config = resolve_file("legacy", text, no_env).unwrap();
        assert_eq!(config.embedding.model.as_deref(), Some("bge-m3"));
        assert!(config.models.get(Role::Embedding).is_none());
    }

    #[test]
    fn two_different_embedding_models_are_refused() {
        let text = "[embedding]\nendpoint = \"http://litellm:4000/v1\"\nmodel = \"bge-m3\"\n\n[models.embedding]\nkind = \"embedding\"\nendpoint = \"http://litellm:4000/v1\"\nmodel = \"other\"\negress = \"local\"\n";
        let error = resolve_file("both", text, no_env).unwrap_err();
        assert_eq!(setting(&error), "models.embedding");
    }

    /// A deployment that keeps its key in `LATTICE_EMBEDDING__API_KEY` and
    /// moves the rest of `[embedding]` under `[models.embedding]`, as the
    /// README's migration says, must not lose the key without a word.
    #[test]
    fn an_older_embedding_key_or_timeout_is_never_dropped_silently() {
        let text = "[models.embedding]\nkind = \"embedding\"\nendpoint = \"http://litellm:4000/v1\"\nmodel = \"bge-m3\"\negress = \"local\"\n";
        let key_only = |name: &str| match name {
            "LATTICE_EMBEDDING__API_KEY" => Some("sk-embed".to_string()),
            _ => None,
        };
        let config = resolve_file("legacy-key", text, key_only).unwrap();
        assert_eq!(config.embedding.api_key.as_deref(), Some("sk-embed"));
        assert_eq!(config.embedding.model.as_deref(), Some("bge-m3"));

        let timeout_only = |name: &str| match name {
            "LATTICE_EMBEDDING__TIMEOUT_SECONDS" => Some("30".to_string()),
            _ => None,
        };
        let error = resolve_file("legacy-timeout", text, timeout_only).unwrap_err();
        assert_eq!(setting(&error), "models.embedding");

        let two_keys = |name: &str| match name {
            "LATTICE_EMBEDDING__API_KEY" => Some("sk-one".to_string()),
            "LATTICE_MODELS__EMBEDDING__API_KEY" => Some("sk-two".to_string()),
            _ => None,
        };
        let error = resolve_file("legacy-two-keys", text, two_keys).unwrap_err();
        assert_eq!(setting(&error), "models.embedding");
        assert!(!format!("{error:?}").contains("sk-"), "{error:?}");
    }

    #[test]
    fn a_wrong_kind_client_is_refused() {
        let section = ModelRole {
            kind: Kind::Generative,
            endpoint: "http://127.0.0.1:1/v1".to_string(),
            model: "m".to_string(),
            egress: Egress::Local,
            api_key: None,
            timeout_seconds: 1,
        };
        assert!(matches!(
            Client::new(Role::Scrub, &section, Kind::Guard),
            Err(ClientError::WrongKind { .. })
        ));
    }

    #[tokio::test]
    async fn the_breaker_opens_after_three_failures_and_calls_no_endpoint() {
        let fake = server(Reply::Status(503)).await;
        let client = Client::new(
            Role::Judge,
            &fake.section(Kind::Generative),
            Kind::Generative,
        )
        .unwrap();
        let body = serde_json::json!({"messages": []});
        for _ in 0..3 {
            let error = client.complete(body.clone(), now()).await.unwrap_err();
            assert_eq!(error, NoAnswer::Status { status: 503 });
        }
        assert_eq!(client.failures(), 3);
        let error = client.complete(body.clone(), now()).await.unwrap_err();
        assert_eq!(error, NoAnswer::BreakerOpen);
        assert_eq!(fake.seen().await.len(), 3, "no request while open");

        fake.answer(Reply::Content("{}".to_string(), None)).await;
        let later = now().saturating_add(BREAKER_WINDOW);
        client.complete(body, later).await.unwrap();
        assert_eq!(client.failures(), 0, "the trial closed it");
    }

    #[tokio::test]
    async fn a_rejection_and_an_unparseable_body_leave_the_breaker_alone() {
        let fake = server(Reply::Status(401)).await;
        let client = Client::new(
            Role::Judge,
            &fake.section(Kind::Generative),
            Kind::Generative,
        )
        .unwrap();
        let body = serde_json::json!({"messages": []});
        for _ in 0..3 {
            let error = client.complete(body.clone(), now()).await.unwrap_err();
            assert_eq!(error, NoAnswer::Rejected { status: 401 });
        }
        fake.answer(Reply::Raw("not a completion".to_string()))
            .await;
        let error = client.complete(body, now()).await.unwrap_err();
        assert!(matches!(error, NoAnswer::Unparseable(_)), "{error:?}");
        assert_eq!(client.failures(), 0);
    }

    #[tokio::test]
    async fn a_stalled_endpoint_is_a_timeout() {
        let fake = server(Reply::Stall).await;
        let client = Client::new(
            Role::Judge,
            &fake.section(Kind::Generative),
            Kind::Generative,
        )
        .unwrap();
        let error = client
            .complete(serde_json::json!({"messages": []}), now())
            .await
            .unwrap_err();
        assert_eq!(error, NoAnswer::Timeout);
        assert_eq!(client.failures(), 1);
    }

    #[tokio::test]
    async fn the_request_carries_the_model_and_the_key() {
        let fake = server(Reply::Content("ok".to_string(), None)).await;
        let client = Client::new(
            Role::Judge,
            &fake.section(Kind::Generative),
            Kind::Generative,
        )
        .unwrap();
        client
            .complete(serde_json::json!({"messages": []}), now())
            .await
            .unwrap();
        let seen = fake.seen().await;
        let request = seen.first().unwrap();
        assert_eq!(request.body["model"], "fake-model");
        assert_eq!(request.authorization.as_deref(), Some("Bearer fake-key"));
    }
}
