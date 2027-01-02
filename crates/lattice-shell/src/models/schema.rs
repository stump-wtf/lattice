//! The JSON schema a generative answer is checked against, and the checker.
//!
//! Only a small subset of JSON Schema is understood: `type`, `properties`,
//! `required`, `additionalProperties` (a boolean), `items`, `enum`,
//! `minimum`, `maximum`, `minItems`, `maxItems`, `minLength`, plus the
//! annotations `title` and `description`. A schema using any other keyword
//! is refused when it is built, because a checker that skipped a keyword it
//! did not know would pass answers the schema forbids.
//!
//! Failure messages name the path and the rule, never the value, which is
//! model output and may hold the content it was asked about.
//!
//! @joestump 01/01/2027 - Added with issue #41: the checker behind the
//!   generative and typed-decision kinds and the `extract` role.
use serde_json::{Map, Value};

/// Keywords the checker enforces or may safely ignore.
const KNOWN: [&str; 13] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "minLength",
    "title",
    "description",
];

/// A schema that uses only keywords the checker enforces.
#[derive(Debug, Clone, PartialEq)]
pub struct Schema(Value);

/// The schema itself is not one the checker can enforce.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("the schema is not usable at {path}: {message}")]
pub struct SchemaError {
    /// Where in the schema.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl Schema {
    /// Checks `value` uses only the supported keywords and shapes.
    pub fn new(value: Value) -> Result<Self, SchemaError> {
        well_formed(&value, "$")?;
        Ok(Self(value))
    }

    /// The schema as JSON, for the request's `response_format`.
    pub fn as_value(&self) -> &Value {
        &self.0
    }

    /// Whether `instance` satisfies the schema. The error names the first
    /// path that fails and the rule it broke.
    pub fn check(&self, instance: &Value) -> Result<(), String> {
        check(&self.0, instance, "$")
    }
}

fn refuse(path: &str, message: impl Into<String>) -> SchemaError {
    SchemaError {
        path: path.to_string(),
        message: message.into(),
    }
}

fn well_formed(schema: &Value, path: &str) -> Result<(), SchemaError> {
    let Some(object) = schema.as_object() else {
        return Err(refuse(path, "a schema must be an object"));
    };
    for (key, value) in object {
        if !KNOWN.contains(&key.as_str()) {
            return Err(refuse(path, format!("`{key}` is not a supported keyword")));
        }
        match key.as_str() {
            "type" => {
                let known = value.as_str().is_some_and(|name| {
                    matches!(
                        name,
                        "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"
                    )
                });
                if !known {
                    return Err(refuse(path, "`type` must be one JSON type name"));
                }
            }
            "properties" => {
                let Some(properties) = value.as_object() else {
                    return Err(refuse(path, "`properties` must be an object"));
                };
                for (name, property) in properties {
                    well_formed(property, &format!("{path}.{name}"))?;
                }
            }
            "required" => {
                let strings = value
                    .as_array()
                    .is_some_and(|names| names.iter().all(Value::is_string));
                if !strings {
                    return Err(refuse(path, "`required` must be a list of names"));
                }
            }
            "additionalProperties" if !value.is_boolean() => {
                return Err(refuse(path, "`additionalProperties` must be a boolean"));
            }
            "items" => well_formed(value, &format!("{path}[]"))?,
            "enum" if !value.is_array() => {
                return Err(refuse(path, "`enum` must be a list"));
            }
            "minimum" | "maximum" if !value.is_number() => {
                return Err(refuse(path, format!("`{key}` must be a number")));
            }
            "minItems" | "maxItems" | "minLength" if !value.is_u64() => {
                return Err(refuse(path, format!("`{key}` must be a whole number")));
            }
            _ => {}
        }
    }
    Ok(())
}

fn type_matches(name: &str, instance: &Value) -> bool {
    match name {
        "object" => instance.is_object(),
        "array" => instance.is_array(),
        "string" => instance.is_string(),
        "number" => instance.as_f64().is_some_and(f64::is_finite),
        "integer" => {
            instance.is_i64()
                || instance.is_u64()
                || instance
                    .as_f64()
                    .is_some_and(|number| number.is_finite() && number.fract() == 0.0)
        }
        "boolean" => instance.is_boolean(),
        "null" => instance.is_null(),
        _ => false,
    }
}

fn check(schema: &Value, instance: &Value, path: &str) -> Result<(), String> {
    let Some(schema) = schema.as_object() else {
        return Err(format!("{path}: the schema is not an object"));
    };
    if let Some(name) = schema.get("type").and_then(Value::as_str)
        && !type_matches(name, instance)
    {
        return Err(format!("{path}: expected {name}"));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(instance)
    {
        return Err(format!("{path}: not one of the allowed values"));
    }
    if let Some(number) = instance.as_f64() {
        if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
            && number < minimum
        {
            return Err(format!("{path}: below the minimum {minimum}"));
        }
        if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
            && number > maximum
        {
            return Err(format!("{path}: above the maximum {maximum}"));
        }
    }
    if let Some(text) = instance.as_str()
        && let Some(least) = schema.get("minLength").and_then(Value::as_u64)
        && (text.chars().count() as u64) < least
    {
        return Err(format!("{path}: shorter than {least} characters"));
    }
    if let Some(items) = instance.as_array() {
        let count = items.len() as u64;
        if let Some(least) = schema.get("minItems").and_then(Value::as_u64)
            && count < least
        {
            return Err(format!("{path}: fewer than {least} items"));
        }
        if let Some(most) = schema.get("maxItems").and_then(Value::as_u64)
            && count > most
        {
            return Err(format!("{path}: more than {most} items"));
        }
        if let Some(item) = schema.get("items") {
            for (index, value) in items.iter().enumerate() {
                check(item, value, &format!("{path}[{index}]"))?;
            }
        }
    }
    if let Some(object) = instance.as_object() {
        check_object(schema, object, path)?;
    }
    Ok(())
}

fn check_object(
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    path: &str,
) -> Result<(), String> {
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                return Err(format!("{path}: `{name}` is missing"));
            }
        }
    }
    let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (name, value) in object {
        match properties.and_then(|properties| properties.get(name)) {
            Some(property) => check(property, value, &format!("{path}.{name}"))?,
            None if closed => return Err(format!("{path}: an unexpected property")),
            None => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn person() -> Schema {
        Schema::new(json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1},
                "age": {"type": "integer", "minimum": 0, "maximum": 150},
                "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 2},
                "kind": {"enum": ["a", "b"]}
            },
            "required": ["name", "age"],
            "additionalProperties": false
        }))
        .unwrap()
    }

    #[test]
    fn a_conforming_value_passes() {
        let value = json!({"name": "x", "age": 3, "tags": ["a"], "kind": "b"});
        assert_eq!(person().check(&value), Ok(()));
    }

    #[test]
    fn each_rule_is_enforced_and_names_its_path() {
        for (value, path) in [
            (json!({"name": "x"}), "$: `age` is missing"),
            (json!({"name": "", "age": 1}), "$.name: shorter"),
            (json!({"name": "x", "age": 1.5}), "$.age: expected integer"),
            (json!({"name": "x", "age": -1}), "$.age: below"),
            (json!({"name": "x", "age": 151}), "$.age: above"),
            (
                json!({"name": "x", "age": 1, "tags": [1]}),
                "$.tags[0]: expected string",
            ),
            (
                json!({"name": "x", "age": 1, "tags": ["a", "b", "c"]}),
                "$.tags: more than",
            ),
            (
                json!({"name": "x", "age": 1, "kind": "c"}),
                "$.kind: not one of",
            ),
            (
                json!({"name": "x", "age": 1, "extra": 1}),
                "$: an unexpected property",
            ),
            (json!([]), "$: expected object"),
        ] {
            let error = person().check(&value).unwrap_err();
            assert!(error.starts_with(path), "{value}: {error}");
        }
    }

    #[test]
    fn a_failure_never_quotes_the_value() {
        let value = json!({"name": "x", "age": 1, "kind": "secret-token-value"});
        let error = person().check(&value).unwrap_err();
        assert!(!error.contains("secret-token-value"), "{error}");
    }

    #[test]
    fn a_keyword_the_checker_does_not_enforce_is_refused() {
        for schema in [
            json!({"type": "string", "pattern": "^a$"}),
            json!({"oneOf": []}),
            json!({"type": "object", "additionalProperties": {"type": "string"}}),
            json!({"type": "strings"}),
            json!({"properties": {"a": {"format": "email"}}}),
        ] {
            assert!(Schema::new(schema.clone()).is_err(), "{schema}");
        }
    }
}
