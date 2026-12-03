//! Checks a JSON value against a JSON Schema, for the subset QED's own schemas use: `type`,
//! `enum`, `const`, `minimum`, `maximum`, `minLength`, `maxLength`, `maxItems`, `required`, `properties`,
//! `additionalProperties`, `items`, local `$ref`, `anyOf`, `oneOf` and `allOf`. `pattern` and
//! `format` are not checked. MCP checks every tool's arguments with it, and the tests check the
//! API's answers against the OpenAPI document with it.

use serde_json::Value;

/// One way a value does not fit its schema.
#[derive(Debug, Clone, PartialEq)]
pub struct Violation {
    /// Where, as dotted keys and indexes (`items.0.status`); empty for the value itself.
    pub path: String,
    /// What is wrong, in a sentence that names the path.
    pub message: String,
}

/// How strictly objects are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Undeclared properties are allowed unless `additionalProperties` is `false`.
    Lenient,
    /// Undeclared properties are a violation unless `additionalProperties` allows them: what the
    /// tests use, so that a field the API sends without describing it is found.
    Strict,
}

/// Every violation of `schema` by `value`. `root` is the document local `$ref`s point into.
pub fn check(value: &Value, schema: &Value, root: &Value, mode: Mode) -> Vec<Violation> {
    let mut out = Vec::new();
    walk(value, schema, root, mode, "", &mut out, 0);
    out
}

/// A JSON type's name for messages: `a string ("5")`.
pub fn describe(v: &Value) -> String {
    let shown = |s: String| {
        if s.chars().count() > 40 {
            format!("{}…", s.chars().take(40).collect::<String>())
        } else {
            s
        }
    };
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => format!("a boolean ({b})"),
        Value::Number(n) => format!("a number ({n})"),
        Value::String(s) => format!("a string ({})", shown(format!("{s:?}"))),
        Value::Array(_) => "an array".into(),
        Value::Object(_) => "an object".into(),
    }
}

fn name(path: &str) -> String {
    if path.is_empty() {
        "The value".into()
    } else {
        path.to_string()
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn resolve<'a>(schema: &'a Value, root: &'a Value) -> &'a Value {
    let mut s = schema;
    for _ in 0..32 {
        match s.get("$ref").and_then(|r| r.as_str()) {
            Some(r) if r.starts_with('#') => match root.pointer(&r[1..]) {
                Some(t) => s = t,
                None => return s,
            },
            _ => return s,
        }
    }
    s
}

fn type_matches(v: &Value, t: &str) -> bool {
    match t {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "string" => v.is_string(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        _ => true,
    }
}

/// The types a schema allows, for a message: `an integer`, `a string or null`.
pub fn expected_types(types: &[&str]) -> String {
    let word = |t: &&str| match *t {
        "integer" => "an integer",
        "object" => "an object",
        "array" => "an array",
        "null" => "null",
        "boolean" => "a boolean",
        "number" => "a number",
        _ => "a string",
    };
    types.iter().map(word).collect::<Vec<_>>().join(" or ")
}

fn walk(
    v: &Value,
    schema: &Value,
    root: &Value,
    mode: Mode,
    path: &str,
    out: &mut Vec<Violation>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let s = resolve(schema, root);
    match s {
        Value::Bool(true) => return,
        Value::Bool(false) => {
            out.push(Violation {
                path: path.into(),
                message: format!("{} is not allowed.", name(path)),
            });
            return;
        }
        Value::Object(_) => {}
        _ => return,
    }
    if let Some(all) = s.get("allOf").and_then(|a| a.as_array()) {
        for sub in all {
            walk(v, sub, root, mode, path, out, depth + 1);
        }
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(any) = s.get(key).and_then(|a| a.as_array()) {
            let fits = any.iter().filter(|sub| {
                let mut o = Vec::new();
                walk(v, sub, root, mode, path, &mut o, depth + 1);
                o.is_empty()
            });
            let n = fits.count();
            let ok = if key == "oneOf" { n == 1 } else { n >= 1 };
            if !ok {
                // Report the branch that comes closest: the one with the fewest violations.
                let best = any
                    .iter()
                    .map(|sub| {
                        let mut o = Vec::new();
                        walk(v, sub, root, mode, path, &mut o, depth + 1);
                        o
                    })
                    .min_by_key(|o| o.len())
                    .unwrap_or_default();
                if best.is_empty() {
                    out.push(Violation {
                        path: path.into(),
                        message: format!("{} fits more than one of its forms.", name(path)),
                    });
                } else {
                    out.extend(best);
                }
            }
        }
    }
    let types: Vec<&str> = match s.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(|t| t.as_str()).collect(),
        _ => vec![],
    };
    if !types.is_empty() && !types.iter().any(|t| type_matches(v, t)) {
        out.push(Violation {
            path: path.into(),
            message: format!(
                "{} must be {}; it was {}.",
                name(path),
                expected_types(&types),
                describe(v)
            ),
        });
        return;
    }
    if let Some(e) = s.get("enum").and_then(|e| e.as_array())
        && !e.contains(v)
    {
        let allowed: Vec<String> = e
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect();
        out.push(Violation {
            path: path.into(),
            message: format!(
                "{} must be one of {}; it was {}.",
                name(path),
                allowed.join(", "),
                describe(v)
            ),
        });
    }
    if let Some(c) = s.get("const")
        && c != v
    {
        out.push(Violation {
            path: path.into(),
            message: format!("{} must be {c}; it was {}.", name(path), describe(v)),
        });
    }
    if let Some(n) = v.as_f64() {
        let min = s.get("minimum").and_then(|m| m.as_f64());
        let max = s.get("maximum").and_then(|m| m.as_f64());
        if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
            let range = match (min, max) {
                (Some(a), Some(b)) => format!("from {a} to {b}"),
                (Some(a), None) => format!("at least {a}"),
                (None, Some(b)) => format!("at most {b}"),
                (None, None) => String::new(),
            };
            out.push(Violation {
                path: path.into(),
                message: format!("{} must be {range}; it was {n}.", name(path)),
            });
        }
    }
    if let Some(text) = v.as_str() {
        let len = text.chars().count() as u64;
        if let Some(m) = s.get("maxLength").and_then(|m| m.as_u64())
            && len > m
        {
            out.push(Violation {
                path: path.into(),
                message: format!("{} is {len} characters long; the most is {m}.", name(path)),
            });
        }
        if let Some(m) = s.get("minLength").and_then(|m| m.as_u64())
            && len < m
        {
            out.push(Violation {
                path: path.into(),
                message: format!("{} is {len} characters long; the least is {m}.", name(path)),
            });
        }
    }
    if let Some(items) = v.as_array()
        && let Some(m) = s.get("maxItems").and_then(|m| m.as_u64())
        && items.len() as u64 > m
    {
        out.push(Violation {
            path: path.into(),
            message: format!("{} has {} items; the most is {m}.", name(path), items.len()),
        });
    }
    if let Some(items) = v.as_array()
        && let Some(item) = s.get("items")
    {
        for (i, x) in items.iter().enumerate() {
            walk(
                x,
                item,
                root,
                mode,
                &join(path, &i.to_string()),
                out,
                depth + 1,
            );
        }
    }
    if let Some(obj) = v.as_object() {
        if let Some(req) = s.get("required").and_then(|r| r.as_array()) {
            for k in req.iter().filter_map(|k| k.as_str()) {
                if !obj.contains_key(k) {
                    out.push(Violation {
                        path: join(path, k),
                        message: format!("{} is required.", join(path, k)),
                    });
                }
            }
        }
        let props = s.get("properties").and_then(|p| p.as_object());
        let additional = s.get("additionalProperties");
        // A schema that only combines others (allOf, anyOf) declares its properties there.
        let combines =
            s.get("allOf").is_some() || s.get("anyOf").is_some() || s.get("oneOf").is_some();
        for (k, x) in obj {
            match props.and_then(|p| p.get(k)) {
                Some(sub) => walk(x, sub, root, mode, &join(path, k), out, depth + 1),
                None => match additional {
                    Some(Value::Bool(false)) => out.push(Violation {
                        path: join(path, k),
                        message: format!("{} is not a known property.", join(path, k)),
                    }),
                    Some(Value::Bool(true)) => {}
                    Some(sub @ Value::Object(_)) => {
                        walk(x, sub, root, mode, &join(path, k), out, depth + 1)
                    }
                    _ if mode == Mode::Strict && props.is_some() && !combines => {
                        out.push(Violation {
                            path: join(path, k),
                            message: format!(
                                "{} is sent but the schema does not describe it.",
                                join(path, k)
                            ),
                        })
                    }
                    _ => {}
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn types_ranges_enums_and_unknown_properties() {
        let schema = json!({"type": "object", "additionalProperties": false, "required": ["id"], "properties": {
            "id": {"type": "string"},
            "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": 50},
            "status": {"type": "string", "enum": ["verified", "conditional"]},
            "mentions": {"type": ["array", "null"], "maxItems": 2, "items": {"type": "string"}}
        }});
        let v = |x| check(&x, &schema, &schema, Mode::Lenient);
        assert!(v(json!({"id": "a", "mentions": ["x", "y"]})).is_empty());
        assert_eq!(
            v(json!({"id": "a", "mentions": ["x", "y", "z"]}))[0].message,
            "mentions has 3 items; the most is 2."
        );
        assert!(v(json!({"id": "a", "limit": 5})).is_empty());
        assert!(v(json!({"id": "a", "limit": null})).is_empty());
        assert_eq!(
            v(json!({"id": "a", "limit": "5"}))[0].message,
            "limit must be an integer or null; it was a string (\"5\")."
        );
        assert_eq!(
            v(json!({"id": "a", "limit": 500}))[0].message,
            "limit must be from 1 to 50; it was 500."
        );
        assert_eq!(
            v(json!({"id": "a", "status": "x"}))[0].message,
            "status must be one of verified, conditional; it was a string (\"x\")."
        );
        assert_eq!(v(json!({}))[0].message, "id is required.");
        assert_eq!(
            v(json!({"id": "a", "k": 1}))[0].message,
            "k is not a known property."
        );
    }

    #[test]
    fn refs_any_of_and_strict_objects() {
        let root = json!({"components": {"schemas": {
            "Ref": {"type": "object", "properties": {"id": {"type": "string"}}}
        }}});
        let schema = json!({"type": "object", "properties": {
            "r": {"anyOf": [{"$ref": "#/components/schemas/Ref"}, {"type": "null"}]}
        }});
        assert!(check(&json!({"r": null}), &schema, &root, Mode::Strict).is_empty());
        assert!(check(&json!({"r": {"id": "x"}}), &schema, &root, Mode::Strict).is_empty());
        let e = check(&json!({"r": {"id": 1}}), &schema, &root, Mode::Strict);
        assert_eq!(e[0].path, "r.id");
        let e = check(
            &json!({"r": {"id": "x", "extra": 1}}),
            &schema,
            &root,
            Mode::Strict,
        );
        assert_eq!(e[0].path, "r.extra");
        assert!(
            check(
                &json!({"r": {"id": "x", "extra": 1}}),
                &schema,
                &root,
                Mode::Lenient
            )
            .is_empty()
        );
    }
}
