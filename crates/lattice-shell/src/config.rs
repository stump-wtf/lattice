//! Layered configuration: built-in defaults, then an optional TOML file, then
//! environment variables, then flags. An empty variable is unset, because it
//! is what `export LATTICE_LISTEN=$TYPO` leaves behind.
//!
//! Every setting has exactly one line in `Config::resolve`, so this file is
//! the whole list of what the binary reads. The prefix is `LATTICE_`
//! and nesting uses `__`, as Switchman itself does, but no setting is shared
//! with it.
//!
//! @joestump-agent 12/26/2026 - Added with the scaffold.
//! @joestump 12/28/2026 - Added the `embedding` section (issue #6). Its API
//!   key is a secret: it is redacted wherever the configuration is printed.
//! @joestump-agent 12/28/2026 - A type error no longer quotes the value it
//!   refused: a key under the wrong setting, or one of digits without its
//!   quotes, was printed in the parse error.
//! @joestump 12/29/2026 - Added `otel.message_content`, whose keep or strip
//!   policy controls message attributes and defaults to keep.
//! @joestump 12/29/2026 - Added named writer tokens for the trace receiver.
//!   The values are secrets: Debug, TOML output and errors show a placeholder.
//! @joestump 01/01/2027 - Added the `hook` section (issue #26): the endpoint,
//!   writer token and agent name the run-outcome hook posts with. The token
//!   is a secret: Debug and TOML output show a placeholder.
//! @review-agent 01/01/2027 - Review of #28: added `hook.timeout_seconds`,
//!   bounded like `embedding.timeout_seconds`, because the hook posted with no
//!   bound at all while an agent session waited on it.
//! @joestump 01/01/2027 - Writer tokens take optional `scopes` and a
//!   `namespace` (issue #39); `crate::auth` validates them at load.
use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{ConfigError, Error};

/// Every setting the binary reads. Unknown keys are refused, so a typo fails
/// at startup instead of being silently ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address the OTLP receiver listens on.
    pub listen: String,
    /// Engram database.
    pub db: Db,
    /// Judge and experiment settings.
    pub eval: Eval,
    /// The run-outcome hook: where it posts and under what agent name.
    pub hook: Hook,
    /// The embedding provider behind LiteLLM.
    pub embedding: Embedding,
    /// OTLP ingestion settings.
    pub otel: Otel,
    /// Who may write traces.
    pub auth: Auth,
}

/// Named bearer tokens for the trace receiver. An empty list is valid on a
/// loopback listen address; the server refuses a non-loopback address without
/// at least one token. The reader token is a distinct secret that opens the
/// read routes; it is not one of the writer tokens.
// Governing: ADR-0004, REQ-001, REQ-002
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Auth {
    /// Writer tokens, each with a name and a secret value.
    pub writer_tokens: Vec<WriterToken>,
    /// The bearer token the read routes accept, distinct from every writer
    /// token. Unset means the read routes refuse. Never printed.
    #[serde(serialize_with = "redact")]
    pub reader_token: Option<String>,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auth")
            .field("writer_tokens", &self.writer_tokens)
            .field("reader_token", &self.reader_token.as_ref().map(|_| "***"))
            .finish()
    }
}

/// One writer token. The name is attribution; `scopes` say what the token
/// may do and `namespace` where. The value is never printed.
// Governing: ADR-0004, REQ-001, REQ-003; ADR-0007 ("Tokens get scopes"), ADR-0009
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriterToken {
    /// The name logged and stored for an accepted export.
    pub name: String,
    /// The bearer token clients present. Never printed.
    #[serde(serialize_with = "redact_value")]
    pub value: String,
    /// What the token may do, by name (`crate::auth::Scope`). Absent means
    /// `traces:write`, so a token configured before scopes keeps working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// The one namespace the token works in. Every scope but `traces:write`
    /// needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl std::fmt::Debug for WriterToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterToken")
            .field("name", &self.name)
            .field("value", &"***")
            .field("scopes", &self.scopes)
            .field("namespace", &self.namespace)
            .finish()
    }
}

/// Writes a placeholder for a token value, never the value.
fn redact_value<S: serde::Serializer>(_value: &String, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str("***")
}

/// OTLP ingestion settings.
// Governing: ADR-0001, REQ-002
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Otel {
    /// Whether message-content attributes are kept or stripped.
    pub message_content: MessageContent,
}

/// The policy for message-content attributes. Secrets have their own
/// unconditional rule and are stripped under both values.
// Governing: ADR-0001, REQ-001, REQ-002
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageContent {
    /// Keep message content and serialize it as JSON on its span.
    #[default]
    Keep,
    /// Empty message-content attribute values before projection.
    Strip,
}

impl std::str::FromStr for MessageContent {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "keep" => Ok(Self::Keep),
            "strip" => Ok(Self::Strip),
            _ => Err("expected keep or strip"),
        }
    }
}

/// The run-outcome hook. Claude Code's `Stop` and `SessionEnd` hooks run
/// `lattice hook`, which posts one terminal `agent.run` span per firing to
/// the receiver, so every run it posts lands with an outcome instead of
/// `unknown`.
// Governing: ADR-0001, REQ-001
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hook {
    /// The OTLP endpoint the hook posts to, without the path.
    pub endpoint: String,
    /// The bearer token the endpoint's writer accepts. Never printed.
    #[serde(serialize_with = "redact")]
    pub token: Option<String>,
    /// The agent name stamped on every run the hook posts.
    pub agent: String,
    /// Bound on one post, in seconds. A Stop hook runs while the agent waits,
    /// so an endpoint that accepts the connection and never answers would
    /// otherwise hold the session open indefinitely.
    pub timeout_seconds: u64,
}

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hook")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token.as_ref().map(|_| "***"))
            .field("agent", &self.agent)
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

impl Default for Hook {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:4318".to_string(),
            token: None,
            agent: "claude-code".to_string(),
            timeout_seconds: 10,
        }
    }
}

/// The embedding provider. Off until an endpoint is set.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Embedding {
    /// Base URL of an OpenAI-shaped embeddings API, LiteLLM's for example
    /// (`http://litellm:4000/v1`). Unset means nothing embeds.
    pub endpoint: Option<String>,
    /// The model name the endpoint serves.
    pub model: Option<String>,
    /// The bearer token for the endpoint. Never printed.
    #[serde(serialize_with = "redact")]
    pub api_key: Option<String>,
    /// How long one request may take.
    pub timeout_seconds: u64,
}

impl std::fmt::Debug for Embedding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Embedding")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

impl Default for Embedding {
    fn default() -> Self {
        Self {
            endpoint: None,
            model: None,
            api_key: None,
            timeout_seconds: 10,
        }
    }
}

/// Writes the key's presence, never the key: `check-config` prints the
/// resolved configuration.
fn redact<S: serde::Serializer>(key: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
    key.as_ref().map(|_| "***").serialize(serializer)
}

/// Engram connection settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Db {
    /// Data directory. Empty means in-memory, which loses everything on exit
    /// and is for tests only.
    pub path: Option<PathBuf>,
}

/// Judge and experiment settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Eval {
    /// Attribute that marks the span that owns a task outcome.
    pub outcome_attribute: String,
    /// Attribute that carries the run identifier on the root span.
    pub run_attribute: String,
    /// Attribute that carries the agent name on the root span.
    pub agent_attribute: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:4318".to_string(),
            db: Db::default(),
            eval: Eval::default(),
            hook: Hook::default(),
            embedding: Embedding::default(),
            otel: Otel::default(),
            auth: Auth::default(),
        }
    }
}

impl Default for Eval {
    fn default() -> Self {
        Self {
            outcome_attribute: "lattice.eval.task_outcome".to_string(),
            run_attribute: "lattice.eval.run_id".to_string(),
            agent_attribute: "lattice.eval.agent".to_string(),
        }
    }
}

/// Environment variable prefix. `listen` is `LATTICE_LISTEN`.
pub const ENV_PREFIX: &str = "LATTICE_";
/// Nested key separator in environment variables.
pub const ENV_SPLIT: &str = "__";
/// Environment variable holding the config file path. It sits inside the
/// prefix but names no setting, so the environment layer skips it.
pub const CONFIG_PATH_KEY: &str = "CONFIG";
/// The same variable's full name, which the `--config` flag reads.
pub const CONFIG_PATH_ENV: &str = "LATTICE_CONFIG";

impl Config {
    /// Resolves configuration in order of increasing precedence: built-in
    /// defaults, the optional config file, then environment variables. Flags
    /// are applied by the caller after this returns.
    pub fn resolve(
        config_path: Option<&PathBuf>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, Error> {
        let mut config = match config_path {
            Some(path) => Self::from_file(path)?,
            None => match env(CONFIG_PATH_ENV).filter(|value| !value.is_empty()) {
                Some(text) => Self::from_file(&PathBuf::from(text))?,
                None => Self::default(),
            },
        };

        if let Some(value) = pick(&env, "LISTEN")? {
            config.listen = value;
        }
        if let Some(value) = pick::<PathBuf>(&env, "DB__PATH")? {
            config.db.path = Some(value);
        }
        if let Some(value) = pick(&env, "EVAL__OUTCOME_ATTRIBUTE")? {
            config.eval.outcome_attribute = value;
        }
        if let Some(value) = pick(&env, "EVAL__RUN_ATTRIBUTE")? {
            config.eval.run_attribute = value;
        }
        if let Some(value) = pick(&env, "EVAL__AGENT_ATTRIBUTE")? {
            config.eval.agent_attribute = value;
        }
        if let Some(value) = pick(&env, "HOOK__ENDPOINT")? {
            config.hook.endpoint = value;
        }
        if let Some(value) = pick(&env, "HOOK__TOKEN")? {
            config.hook.token = Some(value);
        }
        if let Some(value) = pick(&env, "HOOK__AGENT")? {
            config.hook.agent = value;
        }
        if let Some(value) = pick(&env, "HOOK__TIMEOUT_SECONDS")? {
            config.hook.timeout_seconds = value;
        }
        if let Some(value) = pick(&env, "EMBEDDING__ENDPOINT")? {
            config.embedding.endpoint = Some(value);
        }
        if let Some(value) = pick(&env, "EMBEDDING__MODEL")? {
            config.embedding.model = Some(value);
        }
        if let Some(value) = pick(&env, "EMBEDDING__API_KEY")? {
            config.embedding.api_key = Some(value);
        }
        if let Some(value) = pick(&env, "EMBEDDING__TIMEOUT_SECONDS")? {
            config.embedding.timeout_seconds = value;
        }
        if let Some(value) = pick(&env, "OTEL__MESSAGE_CONTENT")? {
            config.otel.message_content = value;
        }
        if let Some(value) = pick::<String>(&env, "AUTH__WRITER_TOKENS")? {
            config.auth.writer_tokens =
                serde_json::from_str(&value).map_err(|_| Error::Config {
                    source: ConfigError::Variable {
                        name: format!("{ENV_PREFIX}AUTH__WRITER_TOKENS"),
                        message: "expected a JSON array of objects with string name and value, and optional scopes and namespace"
                            .to_string(),
                    },
                })?;
        }
        if let Some(value) = pick(&env, "AUTH__READER_TOKEN")? {
            config.auth.reader_token = Some(value);
        }
        config.validate()?;
        Ok(config)
    }

    /// Refuses writer tokens that cannot be used. The message names the
    /// setting and the entry's position, never a name or value that may be
    /// secret.
    // Governing: ADR-0004, REQ-001
    fn validate(&self) -> Result<(), Error> {
        let mut names = HashSet::new();
        let mut values = HashSet::new();
        for (index, token) in self.auth.writer_tokens.iter().enumerate() {
            if token.name.trim().is_empty()
                || token.value.trim().is_empty()
                || !names.insert(token.name.as_str())
                || !values.insert(token.value.as_str())
            {
                return Err(Error::Config {
                    source: ConfigError::Invalid {
                        setting: "auth.writer_tokens",
                        message: format!(
                            "writer {index} needs a non-empty name and value, and names and values must be unique"
                        ),
                    },
                });
            }
        }
        if let Some(value) = self.auth.reader_token.as_deref()
            && value.trim().is_empty()
        {
            return Err(Error::Config {
                source: ConfigError::Invalid {
                    setting: "auth.reader_token",
                    message: "the reader token needs a non-empty value".to_string(),
                },
            });
        }
        // The read routes accept the reader credential and refuse a writer one,
        // which is only a separation while the two secrets differ. Reusing a
        // writer token as the reader token quietly opens the read routes to
        // every writer.
        if let Some(value) = self.auth.reader_token.as_deref()
            && self
                .auth
                .writer_tokens
                .iter()
                .any(|token| token.value.trim() == value.trim())
        {
            return Err(Error::Config {
                source: ConfigError::Invalid {
                    setting: "auth.reader_token",
                    message: "the reader token must differ from every writer token".to_string(),
                },
            });
        }
        crate::auth::validate(&self.auth.writer_tokens)?;
        Ok(())
    }

    fn from_file(path: &PathBuf) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Config {
            source: ConfigError::Read {
                path: path.clone(),
                source,
            },
        })?;
        let mut config: Self = toml::from_str(&text).map_err(|source| Error::Config {
            source: ConfigError::Parse {
                path: path.clone(),
                message: parse_message(&text, &source),
            },
        })?;
        config.embedding.endpoint = non_empty(config.embedding.endpoint);
        config.embedding.model = non_empty(config.embedding.model);
        config.embedding.api_key = non_empty(config.embedding.api_key);
        config.hook.token = non_empty(config.hook.token);
        Ok(config)
    }
}

/// Reads an optional string from the file, treating one that is blank as unset.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// Describes a parse failure without the source line it points at, which may
/// hold a secret such as `embedding.api_key`.
fn parse_message(text: &str, error: &toml::de::Error) -> String {
    let message = without_value(error.message());
    match error.span() {
        Some(span) => {
            let before = text.get(..span.start).unwrap_or("");
            let line = before.matches('\n').count().saturating_add(1);
            format!("{message} (line {line})")
        }
        None => message,
    }
}

/// Drops the value serde quotes when a setting has the wrong type, keeping
/// its kind: `invalid type: string "sk-...", expected u64` names what was
/// refused, and that may be a key put under the wrong setting or written
/// without its quotes. Every other message passes through unchanged.
fn without_value(message: &str) -> String {
    for prefix in ["invalid type: ", "invalid value: "] {
        let Some(rest) = message.strip_prefix(prefix) else {
            continue;
        };
        // The last one: the refused value may hold the same words.
        let Some((refused, expected)) = rest.rsplit_once(", expected ") else {
            continue;
        };
        let kind = refused.split(['"', '`']).next().unwrap_or("").trim_end();
        return format!("{prefix}{kind}, expected {expected}");
    }
    message.to_string()
}

/// Reads one environment variable under the prefix, treating an empty value
/// as unset.
fn pick<T: std::str::FromStr>(
    env: &impl Fn(&str) -> Option<String>,
    key: &str,
) -> Result<Option<T>, Error>
where
    T::Err: std::fmt::Display,
{
    let name = format!("{ENV_PREFIX}{key}");
    match env(&name).filter(|text| !text.is_empty()) {
        Some(text) => match text.parse() {
            Ok(value) => Ok(Some(value)),
            Err(error) => Err(Error::Config {
                source: ConfigError::Variable {
                    name,
                    message: error.to_string(),
                },
            }),
        },
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn defaults_are_used_with_no_file_and_no_environment() {
        let config = Config::resolve(None, no_env).unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.listen, "127.0.0.1:4318");
        assert!(config.db.path.is_none());
    }

    #[test]
    fn an_empty_variable_is_unset() {
        let env = |name: &str| {
            if name == "LATTICE_LISTEN" {
                Some(String::new())
            } else {
                None
            }
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(config.listen, "127.0.0.1:4318");
    }

    #[test]
    fn the_environment_overrides_the_default() {
        let env = |name: &str| {
            if name == "LATTICE_LISTEN" {
                Some("127.0.0.1:9".to_string())
            } else if name == "LATTICE_DB__PATH" {
                Some("/tmp/x".to_string())
            } else {
                None
            }
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(config.listen, "127.0.0.1:9");
        assert_eq!(config.db.path, Some(PathBuf::from("/tmp/x")));
    }

    #[test]
    fn the_embedding_section_is_off_by_default() {
        let config = Config::resolve(None, no_env).unwrap();
        assert_eq!(config.embedding, Embedding::default());
        assert_eq!(config.embedding.endpoint, None);
        assert_eq!(config.embedding.timeout_seconds, 10);
    }

    #[test]
    fn the_embedding_variables_and_file_set_their_keys() {
        let env = |name: &str| match name {
            "LATTICE_EMBEDDING__ENDPOINT" => Some("http://litellm:4000/v1".to_string()),
            "LATTICE_EMBEDDING__MODEL" => Some("embed-model".to_string()),
            "LATTICE_EMBEDDING__API_KEY" => Some("sk-test".to_string()),
            "LATTICE_EMBEDDING__TIMEOUT_SECONDS" => Some("3".to_string()),
            _ => None,
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(
            config.embedding.endpoint.as_deref(),
            Some("http://litellm:4000/v1")
        );
        assert_eq!(config.embedding.model.as_deref(), Some("embed-model"));
        assert_eq!(config.embedding.api_key.as_deref(), Some("sk-test"));
        assert_eq!(config.embedding.timeout_seconds, 3);
    }

    #[test]
    fn the_embedding_key_is_never_printed() {
        let config = Embedding {
            api_key: Some("sk-test".to_string()),
            ..Embedding::default()
        };
        assert!(!format!("{config:?}").contains("sk-test"));
        assert!(!toml::to_string(&config).unwrap().contains("sk-test"));
    }

    #[test]
    fn zero_one_and_many_writer_tokens_are_valid() {
        let zero = Config::resolve(None, no_env).unwrap();
        assert!(zero.auth.writer_tokens.is_empty());

        let one = |name: &str| match name {
            "LATTICE_AUTH__WRITER_TOKENS" => {
                Some(r#"[{"name":"alpha","value":"raw-alpha"}]"#.to_string())
            }
            _ => None,
        };
        let config = Config::resolve(None, one).unwrap();
        assert_eq!(config.auth.writer_tokens.len(), 1);
        assert_eq!(config.auth.writer_tokens[0].name, "alpha");
        assert_eq!(config.auth.writer_tokens[0].value, "raw-alpha");

        let dir = std::env::temp_dir().join(format!("lattice-cfg-writers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("writers.toml");
        std::fs::write(
            &path,
            "[[auth.writer_tokens]]\nname = \"alpha\"\nvalue = \"raw-alpha\"\n\n[[auth.writer_tokens]]\nname = \"beta\"\nvalue = \"raw-beta\"\n",
        )
        .unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.auth.writer_tokens.len(), 2);
        assert_eq!(config.auth.writer_tokens[1].name, "beta");
    }

    #[test]
    fn writer_token_values_are_never_printed_or_echoed_in_errors() {
        let config = Config {
            auth: Auth {
                writer_tokens: vec![WriterToken {
                    name: "alpha".to_string(),
                    value: "raw-secret-token".to_string(),
                    scopes: None,
                    namespace: None,
                }],
                reader_token: None,
            },
            ..Config::default()
        };
        let debug = format!("{config:?}");
        let toml = toml::to_string(&config).unwrap();
        assert!(!debug.contains("raw-secret-token"), "{debug}");
        assert!(!toml.contains("raw-secret-token"), "{toml}");
        assert!(toml.contains("***"), "{toml}");

        let bad_env = |name: &str| match name {
            "LATTICE_AUTH__WRITER_TOKENS" => Some("raw-secret-token".to_string()),
            _ => None,
        };
        let error = Config::resolve(None, bad_env).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("raw-secret-token"), "{text}");

        let duplicate = |name: &str| {
            match name {
            "LATTICE_AUTH__WRITER_TOKENS" => Some(
                r#"[{"name":"alpha","value":"raw-secret-one"},{"name":"alpha","value":"raw-secret-two"}]"#
                    .to_string(),
            ),
            _ => None,
        }
        };
        let error = Config::resolve(None, duplicate).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(!text.contains("raw-secret-one"), "{text}");
        assert!(!text.contains("raw-secret-two"), "{text}");
    }

    #[test]
    fn message_content_defaults_to_keep_and_accepts_both_values() {
        let config = Config::resolve(None, no_env).unwrap();
        assert_eq!(config.otel.message_content, MessageContent::Keep);
        for (value, want) in [
            ("keep", MessageContent::Keep),
            ("strip", MessageContent::Strip),
        ] {
            let env = |name: &str| {
                if name == "LATTICE_OTEL__MESSAGE_CONTENT" {
                    Some(value.to_string())
                } else {
                    None
                }
            };
            let config = Config::resolve(None, env).unwrap();
            assert_eq!(config.otel.message_content, want, "{value}");
        }
        let dir = std::env::temp_dir().join(format!("lattice-cfg-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("policy.toml");
        std::fs::write(&path, "[otel]\nmessage_content = \"strip\"\n").unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.otel.message_content, MessageContent::Strip);
    }

    #[test]
    fn an_unknown_message_content_value_fails_without_echoing_it() {
        let env = |name: &str| {
            if name == "LATTICE_OTEL__MESSAGE_CONTENT" {
                Some("secret-bananas".to_string())
            } else {
                None
            }
        };
        let error = Config::resolve(None, env).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, Error::Config { .. }));
        assert!(!text.contains("secret-bananas"), "{text}");
        assert!(text.contains("expected keep or strip"), "{text}");
    }

    #[test]
    fn duplicate_writer_values_are_refused_without_echoing_them() {
        let duplicate = |name: &str| {
            match name {
            "LATTICE_AUTH__WRITER_TOKENS" => Some(
                r#"[{"name":"alpha","value":"raw-shared-secret"},{"name":"beta","value":"raw-shared-secret"}]"#
                    .to_string(),
            ),
            _ => None,
        }
        };
        let error = Config::resolve(None, duplicate).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, Error::Config { .. }), "{text}");
        assert!(!text.contains("raw-shared-secret"), "{text}");
    }

    #[test]
    fn an_empty_embedding_endpoint_is_unset() {
        let env = |name: &str| {
            if name == "LATTICE_EMBEDDING__ENDPOINT" {
                Some(String::new())
            } else {
                None
            }
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(config.embedding.endpoint, None);
    }

    #[test]
    fn blank_strings_in_a_file_are_unset() {
        let dir = std::env::temp_dir().join(format!("lattice-cfg-blank-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blank.toml");
        let config_text = "[embedding]\nendpoint = \"\"\nmodel = \" \"\napi_key = \"\"\n";
        std::fs::write(&path, config_text).unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.embedding.endpoint, None);
        assert_eq!(config.embedding.model, None);
        assert_eq!(config.embedding.api_key, None);
        assert_eq!(config.embedding.timeout_seconds, 10);
    }

    #[test]
    fn a_named_file_that_does_not_exist_is_an_error() {
        let error =
            Config::resolve(Some(&PathBuf::from("/nonexistent/lattice.toml")), no_env).unwrap_err();
        assert!(matches!(error, Error::Config { .. }));
    }

    #[test]
    fn a_misspelled_key_in_a_file_fails() {
        let dir = std::env::temp_dir().join(format!("lattice-cfg-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.toml");
        std::fs::write(&path, "listenn = \"x\"\n").unwrap();
        let error = Config::resolve(Some(&path), no_env).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(error, Error::Config { .. }));
    }

    #[test]
    fn a_parse_error_does_not_echo_the_offending_line() {
        let dir = std::env::temp_dir().join(format!("lattice-cfg-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secret.toml");
        std::fs::write(&path, "[embedding]\napi_keyy = \"sk-test-secret\"\n").unwrap();
        let error = Config::resolve(Some(&path), no_env).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!error.to_string().contains("sk-test-secret"));
        let Error::Config { source } = &error else {
            panic!("not a config error: {error:?}");
        };
        let text = source.to_string();
        assert!(!text.contains("sk-test-secret"), "{text}");
        assert!(text.contains("api_keyy"), "{text}");
        assert!(text.contains("line 2"), "{text}");
    }

    #[test]
    fn a_type_error_names_the_kind_and_not_the_value() {
        let dir = std::env::temp_dir().join(format!("lattice-cfg-type-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in [
            // A key pasted under the wrong setting.
            (
                "wrong.toml",
                "[embedding]\ntimeout_seconds = \"sk-test-secret\"\n",
            ),
            // A key of digits written without its quotes.
            ("digits.toml", "[embedding]\napi_key = 73190428865\n"),
            // A value that holds the words the message is split on.
            (
                "words.toml",
                "[embedding]\ntimeout_seconds = \"sk-a, expected sk-test-secret\"\n",
            ),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            let error = Config::resolve(Some(&path), no_env).unwrap_err();
            let Error::Config { source } = &error else {
                panic!("{name}: not a config error: {error:?}");
            };
            // What an operator reads, and what a log line holds.
            let error = format!("{error}: {source} {error:?}");
            assert!(!error.contains("sk-"), "{name}: {error}");
            assert!(!error.contains("73190428865"), "{name}: {error}");
            assert!(error.contains("invalid type: "), "{name}: {error}");
            assert!(error.contains(", expected "), "{name}: {error}");
            assert!(error.contains("line 2"), "{name}: {error}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_message_with_no_value_passes_through() {
        for message in [
            "unknown field `api_keyy`, expected one of `endpoint`, `model`",
            "invalid type: map, expected a string",
            "string values must be quoted, expected literal string",
        ] {
            assert_eq!(without_value(message), message);
        }
        assert_eq!(
            without_value("invalid type: string \"a\", expected u64"),
            "invalid type: string, expected u64"
        );
        assert_eq!(
            without_value("invalid value: integer `-1`, expected u64"),
            "invalid value: integer, expected u64"
        );
    }

    #[test]
    fn a_file_sets_nested_settings() {
        let dir = std::env::temp_dir().join(format!("lattice-cfg-good-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("good.toml");
        std::fs::write(&path, "[eval]\noutcome_attribute = \"x.y\"\n").unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.eval.outcome_attribute, "x.y");
        assert_eq!(config.listen, "127.0.0.1:4318");
    }

    #[test]
    fn the_hook_section_defaults_and_takes_its_variables() {
        let config = Config::resolve(None, no_env).unwrap();
        assert_eq!(config.hook, Hook::default());
        assert_eq!(config.hook.endpoint, "http://127.0.0.1:4318");
        assert_eq!(config.hook.agent, "claude-code");
        assert_eq!(config.hook.token, None);
        assert_eq!(config.hook.timeout_seconds, 10);

        let env = |name: &str| match name {
            "LATTICE_HOOK__ENDPOINT" => Some("https://lattice.example".to_string()),
            "LATTICE_HOOK__TOKEN" => Some("hook-secret".to_string()),
            "LATTICE_HOOK__AGENT" => Some("crush".to_string()),
            "LATTICE_HOOK__TIMEOUT_SECONDS" => Some("3".to_string()),
            _ => None,
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(config.hook.endpoint, "https://lattice.example");
        assert_eq!(config.hook.token.as_deref(), Some("hook-secret"));
        assert_eq!(config.hook.agent, "crush");
        assert_eq!(config.hook.timeout_seconds, 3);
    }

    #[test]
    fn the_hook_token_is_never_printed() {
        let config = Hook {
            token: Some("hook-secret".to_string()),
            ..Hook::default()
        };
        assert!(!format!("{config:?}").contains("hook-secret"));
        assert!(!toml::to_string(&config).unwrap().contains("hook-secret"));

        let dir = std::env::temp_dir().join(format!("lattice-cfg-hook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hook.toml");
        std::fs::write(
            &path,
            "[hook]\nendpoint = \"\"\ntoken = \" \"\nagent = \"\"\n",
        )
        .unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(config.hook.endpoint, "");
        assert_eq!(config.hook.token, None, "a blank token is unset");
    }

    #[test]
    fn the_reader_token_is_unset_by_default() {
        let config = Config::resolve(None, no_env).unwrap();
        assert_eq!(config.auth.reader_token, None);
    }

    #[test]
    fn the_reader_token_is_set_by_environment_and_file() {
        let env = |name: &str| match name {
            "LATTICE_AUTH__READER_TOKEN" => Some("raw-reader-token".to_string()),
            _ => None,
        };
        let config = Config::resolve(None, env).unwrap();
        assert_eq!(
            config.auth.reader_token.as_deref(),
            Some("raw-reader-token")
        );

        let dir = std::env::temp_dir().join(format!("lattice-cfg-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reader.toml");
        std::fs::write(&path, "[auth]\nreader_token = \"file-reader-token\"\n").unwrap();
        let config = Config::resolve(Some(&path), no_env).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            config.auth.reader_token.as_deref(),
            Some("file-reader-token")
        );
    }

    #[test]
    fn the_reader_token_value_is_never_printed() {
        let config = Config {
            auth: Auth {
                writer_tokens: vec![WriterToken {
                    name: "alpha".to_string(),
                    value: "raw-writer-token".to_string(),
                    scopes: None,
                    namespace: None,
                }],
                reader_token: Some("raw-reader-token".to_string()),
            },
            ..Config::default()
        };
        let debug = format!("{config:?}");
        let toml = toml::to_string(&config).unwrap();
        assert!(!debug.contains("raw-reader-token"), "{debug}");
        assert!(!toml.contains("raw-reader-token"), "{toml}");
        assert!(toml.contains("***"), "{toml}");
        assert!(toml.contains("alpha"), "{toml}");
    }

    #[test]
    fn an_empty_reader_token_is_refused_without_echoing_it() {
        let dir =
            std::env::temp_dir().join(format!("lattice-cfg-empty-reader-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("empty-reader.toml");
        std::fs::write(&path, "[auth]\nreader_token = \"   \"\n").unwrap();
        let error = Config::resolve(Some(&path), no_env).unwrap_err();
        std::fs::remove_dir_all(&dir).unwrap();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, Error::Config { .. }), "{text}");
        assert!(text.contains("auth.reader_token"), "{text}");
    }

    #[test]
    fn a_reader_token_reused_from_a_writer_is_refused() {
        let env = |name: &str| match name {
            "LATTICE_AUTH__WRITER_TOKENS" => {
                Some(r#"[{"name":"alpha","value":"shared-secret"}]"#.to_string())
            }
            "LATTICE_AUTH__READER_TOKEN" => Some("shared-secret".to_string()),
            _ => None,
        };
        let error = Config::resolve(None, env).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, Error::Config { .. }), "{text}");
        assert!(text.contains("auth.reader_token"), "{text}");
        assert!(!text.contains("shared-secret"), "{text}");
    }
}
