//! Scoped, namespaced tokens: what a named token may do, and where.
//!
//! A writer token names its `scopes` and, for anything beyond writing
//! traces, the one `namespace` it works in. An entry that lists no scopes
//! keeps ADR-0004's meaning, `traces:write`, so a deployed token works
//! unchanged. The auth layer resolves every authenticated request to a
//! [`Caller`] that handlers read; a valid token without the route's scope is
//! refused 403, a missing or wrong one stays 401.
//!
//! Governing: ADR-0007 ("Tokens get scopes"), ADR-0009 (one namespace per
//! credential), ADR-0004 (named writer tokens).
//!
//! @joestump 01/01/2027 - Added with issue #39: scopes and a namespace on
//!   named tokens, the `Caller` the auth layer resolves, and the check that
//!   refuses a memory, file or skill scope on a token with no namespace.
//! @review-agent 01/02/2027 - Review of #47: added the seventh scope,
//!   `files:read`, which ADR-0011 wrote into ADR-0007's list while this
//!   branch was open, so `Scope::ALL` is the ADR's list again.
use std::collections::HashSet;

use crate::config::{Config, WriterToken};
use crate::error::{ConfigError, Error};

/// One permission a token may carry. The wire form is the string in
/// [`Scope::as_str`], the same in TOML, the environment and logs.
// Governing: ADR-0007 ("Tokens get scopes")
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Post OTLP exports to `POST /v1/traces`.
    TracesWrite,
    /// Search and read memories.
    MemoriesRead,
    /// Save memories.
    MemoriesWrite,
    /// Ingest files.
    FilesWrite,
    /// Read a file's bytes back, through Lattice (ADR-0011).
    FilesRead,
    /// List and read promoted skills.
    SkillsRead,
    /// Forget any memory in the namespace, not only the caller's own.
    MemoriesAdmin,
}

impl Scope {
    /// Every scope, in the order the ADR lists them.
    pub const ALL: [Scope; 7] = [
        Scope::TracesWrite,
        Scope::MemoriesRead,
        Scope::MemoriesWrite,
        Scope::FilesWrite,
        Scope::FilesRead,
        Scope::SkillsRead,
        Scope::MemoriesAdmin,
    ];

    /// The scope a token gets when its entry lists none: what every token
    /// meant before scopes existed.
    pub const DEFAULT: Scope = Scope::TracesWrite;

    /// The configured and logged name.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::TracesWrite => "traces:write",
            Scope::MemoriesRead => "memories:read",
            Scope::MemoriesWrite => "memories:write",
            Scope::FilesWrite => "files:write",
            Scope::FilesRead => "files:read",
            Scope::SkillsRead => "skills:read",
            Scope::MemoriesAdmin => "memories:admin",
        }
    }

    /// Whether a token carrying this scope must also name a namespace. Only
    /// writing traces is namespace-free: every other scope reads or writes a
    /// namespace's graph, and a credential resolves to exactly one.
    // Governing: ADR-0009 ("a token without one may write traces only")
    pub fn needs_namespace(self) -> bool {
        !matches!(self, Scope::TracesWrite)
    }
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Scope {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Scope::ALL
            .into_iter()
            .find(|scope| scope.as_str() == value)
            .ok_or(())
    }
}

/// Who an authenticated request is: the token's name, what it may do, and
/// the namespace it works in. Inserted by the auth layer as a request
/// extension, so a handler takes `Extension<Caller>`. It holds no secret.
// Governing: ADR-0007 ("Tokens get scopes"), ADR-0009
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The token's name: the attribution logged and stored.
    pub name: String,
    /// What the token may do. Empty only for a token that bypassed load
    /// validation with a scope that does not parse: that one may do nothing.
    pub scopes: Vec<Scope>,
    /// The one namespace the token works in; `None` only for a token that
    /// may write traces and nothing else.
    pub namespace: Option<String>,
}

impl Caller {
    /// Resolves a configured token. The configuration was validated at
    /// load, so every scope parses; one that does not is dropped rather than
    /// granted.
    pub fn from_token(token: &WriterToken) -> Self {
        let scopes = match token.scopes.as_deref() {
            None | Some([]) => vec![Scope::DEFAULT],
            Some(names) => {
                let mut scopes: Vec<Scope> = Vec::new();
                for scope in names.iter().filter_map(|name| name.parse().ok()) {
                    if !scopes.contains(&scope) {
                        scopes.push(scope);
                    }
                }
                scopes
            }
        };
        Self {
            name: token.name.clone(),
            scopes,
            namespace: token.namespace.clone(),
        }
    }

    /// Whether the caller carries `scope`.
    pub fn has(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// Refuses with 403 unless the caller carries `scope`. For handlers that
    /// decide per call, such as one MCP tool among several on one route.
    pub fn require(&self, scope: Scope) -> Result<(), Error> {
        if self.has(scope) {
            Ok(())
        } else {
            Err(Error::Forbidden(scope))
        }
    }
}

/// The scope a named-token route requires, by path. `None` means the route
/// sets no scope of its own (a path with no route, which answers 404 once the
/// token is known to be valid).
// Governing: ADR-0007 ("Tokens get scopes")
pub fn route_scope(path: &str) -> Option<Scope> {
    match path {
        "/v1/traces" => Some(Scope::TracesWrite),
        _ => None,
    }
}

/// Refuses scopes a token cannot use: an unknown scope, an empty list, a
/// blank namespace, or any scope beyond `traces:write` on a token with no
/// namespace. The message names the token and the setting, never its value,
/// and never the unknown scope's text, which may be a value pasted into the
/// wrong field.
// Governing: ADR-0007 ("Tokens get scopes"), ADR-0009 (Confirmation: "check-config
// refuses a memory or file scope on a token without a namespace")
pub fn validate(tokens: &[WriterToken]) -> Result<(), Error> {
    for token in tokens {
        let name = token.name.as_str();
        if let Some(namespace) = token.namespace.as_deref()
            && namespace.trim().is_empty()
        {
            return Err(invalid(format!(
                "writer {name:?} has a blank namespace; set one or leave it out"
            )));
        }
        let Some(scopes) = token.scopes.as_deref() else {
            continue;
        };
        if scopes.is_empty() {
            return Err(invalid(format!(
                "writer {name:?} lists no scopes; leave scopes out for {}",
                Scope::DEFAULT
            )));
        }
        let mut seen = HashSet::new();
        for text in scopes {
            let Ok(scope) = text.parse::<Scope>() else {
                return Err(invalid(format!(
                    "writer {name:?} has an unknown scope; expected one of {}",
                    Scope::ALL.map(Scope::as_str).join(", ")
                )));
            };
            if !seen.insert(scope) {
                continue;
            }
            if scope.needs_namespace() && token.namespace.is_none() {
                return Err(invalid(format!(
                    "writer {name:?} has scope {scope}, which needs a namespace (ADR-0009)"
                )));
            }
        }
    }
    Ok(())
}

fn invalid(message: String) -> Error {
    Error::Config {
        source: ConfigError::Invalid {
            setting: "auth.writer_tokens",
            message,
        },
    }
}

/// The note `check-config` prints when a token names a namespace. The graph
/// is embedded, which has no accounts, so nothing below Lattice refuses a
/// cross-namespace read; an operator should know that. `None` when no token
/// names a namespace, so a trace-only deployment prints nothing new.
// Governing: ADR-0009 ("Embedded mode ... enforces it in Lattice alone, and
// `check-config` says so")
pub fn isolation_note(config: &Config) -> Option<&'static str> {
    config
        .auth
        .writer_tokens
        .iter()
        .any(|token| token.namespace.is_some())
        .then_some(
            "note: the graph is embedded, so namespace isolation is enforced by Lattice alone (ADR-0009)",
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(scopes: Option<&[&str]>, namespace: Option<&str>) -> WriterToken {
        WriterToken {
            name: "alpha".to_string(),
            value: "raw-secret-value".to_string(),
            scopes: scopes.map(|list| list.iter().map(|s| (*s).to_string()).collect()),
            namespace: namespace.map(str::to_string),
        }
    }

    #[test]
    fn every_scope_round_trips_through_its_name() {
        for scope in Scope::ALL {
            assert_eq!(scope.as_str().parse::<Scope>(), Ok(scope));
        }
        assert!("traces:read".parse::<Scope>().is_err());
    }

    /// The list is ADR-0007's, in its order: a scope the ADR gains is a
    /// scope here, so `check-config` never refuses a name the ADR allows.
    #[test]
    fn the_scopes_are_the_seven_names_adr_0007_lists_in_order() {
        assert_eq!(
            Scope::ALL.map(Scope::as_str),
            [
                "traces:write",
                "memories:read",
                "memories:write",
                "files:write",
                "files:read",
                "skills:read",
                "memories:admin",
            ]
        );
    }

    #[test]
    fn a_token_with_no_scopes_may_write_traces_and_nothing_else() {
        let caller = Caller::from_token(&token(None, None));
        assert_eq!(caller.scopes, vec![Scope::TracesWrite]);
        assert!(caller.has(Scope::TracesWrite));
        assert!(!caller.has(Scope::MemoriesRead));
        assert!(caller.require(Scope::MemoriesRead).is_err());
        assert_eq!(caller.name, "alpha");
        assert_eq!(caller.namespace, None);
    }

    #[test]
    fn listed_scopes_are_granted_once_each() {
        let caller = Caller::from_token(&token(
            Some(&["memories:read", "memories:write", "memories:read"]),
            Some("joe"),
        ));
        assert_eq!(
            caller.scopes,
            vec![Scope::MemoriesRead, Scope::MemoriesWrite]
        );
        assert!(
            !caller.has(Scope::TracesWrite),
            "listing scopes replaces the default"
        );
        assert_eq!(caller.namespace.as_deref(), Some("joe"));
    }

    /// A token built without load-time validation, say by a caller of
    /// `App::new`, fails closed: an unknown scope grants nothing, not the
    /// default.
    #[test]
    fn an_unparsed_scope_grants_nothing() {
        let caller = Caller::from_token(&token(Some(&["traces:writ"]), Some("joe")));
        assert!(caller.scopes.is_empty());
        assert!(caller.require(Scope::TracesWrite).is_err());
    }

    #[test]
    fn only_traces_write_is_namespace_free() {
        for scope in Scope::ALL {
            assert_eq!(
                scope.needs_namespace(),
                scope != Scope::TracesWrite,
                "{scope}"
            );
        }
    }

    #[test]
    fn a_scope_beyond_traces_write_without_a_namespace_is_refused() {
        for scope in Scope::ALL
            .into_iter()
            .filter(|scope| scope.needs_namespace())
        {
            let error = validate(&[token(Some(&[scope.as_str()]), None)]).unwrap_err();
            let text = format!("{error}: {error:?}");
            assert!(text.contains("alpha"), "names the token: {text}");
            assert!(text.contains("needs a namespace"), "{text}");
            assert!(!text.contains("raw-secret-value"), "{text}");
        }
        assert!(validate(&[token(Some(&["traces:write"]), None)]).is_ok());
        assert!(validate(&[token(Some(&["memories:admin"]), Some("joe"))]).is_ok());
    }

    #[test]
    fn an_unknown_scope_is_refused_without_echoing_it() {
        let error = validate(&[token(Some(&["raw-secret-scope"]), Some("joe"))]).unwrap_err();
        let text = format!("{error}: {error:?}");
        assert!(text.contains("unknown scope"), "{text}");
        assert!(text.contains("alpha"), "{text}");
        assert!(!text.contains("raw-secret-scope"), "{text}");
        assert!(!text.contains("raw-secret-value"), "{text}");
    }

    #[test]
    fn an_empty_scope_list_and_a_blank_namespace_are_refused() {
        assert!(validate(&[token(Some(&[]), None)]).is_err());
        assert!(validate(&[token(None, Some("  "))]).is_err());
    }

    #[test]
    fn the_isolation_note_appears_only_with_a_namespace() {
        let mut config = Config::default();
        config.auth.writer_tokens = vec![token(None, None)];
        assert_eq!(isolation_note(&config), None);
        config.auth.writer_tokens = vec![token(Some(&["memories:read"]), Some("joe"))];
        let note = isolation_note(&config).unwrap();
        assert!(note.contains("Lattice alone"), "{note}");
        assert!(note.contains("ADR-0009"), "{note}");
    }
}
