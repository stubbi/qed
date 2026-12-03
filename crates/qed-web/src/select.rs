//! Which fields of a record an answer carries. REST reads take `fields`, a comma-separated list of
//! a record's fields; MCP tools take `detail`, `concise` or `full`. Both resolve to a [`Pick`].
//!
//! A record type states its shape in its own schema, with two marks:
//!
//! - `#[schemars(extend("x-record" = "theorem"))]` on the type: `fields` selects from it, and
//!   messages call it a theorem.
//! - `#[schemars(extend("x-detail" = "always"))]` on a field: sent whatever `fields` names. A
//!   record that shows an entry marks its status and the date of the run behind it (AGENTS.md,
//!   "Rules").
//! - `#[schemars(extend("x-detail" = "concise"))]` on a field: sent with `detail: concise`. A
//!   field of a type that marks any field, and is not marked itself, comes with `detail: full`
//!   only.
//!
//! So a field added to a record is selectable, listed in the OpenAPI `fields` parameter and
//! described in the MCP output schemas with no other change; whether it is `concise` is the one
//! decision left, made on the field. [`Shape::of`] reads the marks from the generated schema, and
//! [`publish`] states them as `required` and removes them from every schema QED publishes.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::marker::PhantomData;

use schemars::generate::Contract;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::api::ApiError;

/// The longest `fields` value QED reads, in characters, as the schemas' `maxLength` counts them.
/// Every record's field names together are shorter, so a longer value names a field twice or one
/// that does not exist; refusing it first keeps the work a request can cause small, whatever it
/// sends.
pub const MAX_FIELDS: usize = 1_000;

/// The mark on a type that `fields` selects from; its value names the record in messages.
const RECORD: &str = "x-record";
/// The mark on a field: `always` or `concise`.
const DETAIL: &str = "x-detail";

/// The fields of one record type, read from its schema.
#[derive(Debug, Clone, Default)]
pub struct Shape {
    /// What messages call the record, such as `theorem`; empty for a type `fields` does not
    /// select from.
    pub record: String,
    /// Every field, in alphabetical order.
    pub fields: Vec<String>,
    /// Sent whatever `fields` names.
    pub always: Vec<String>,
    /// Sent with `detail: concise`, besides `always`.
    pub concise: Vec<String>,
}

impl Shape {
    /// The shape of `T`, from the marks in its serialized schema.
    pub fn of<T: JsonSchema>() -> Shape {
        Shape::from_schema(&crate::openapi::marked::<T>(Contract::Serialize))
    }

    fn from_schema(schema: &Value) -> Shape {
        let mut shape = Shape {
            record: schema
                .get(RECORD)
                .and_then(|r| r.as_str())
                .unwrap_or_default()
                .to_string(),
            ..Shape::default()
        };
        if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
            for (name, s) in props {
                shape.fields.push(name.clone());
                match s.get(DETAIL).and_then(|d| d.as_str()) {
                    Some("always") => shape.always.push(name.clone()),
                    Some("concise") => shape.concise.push(name.clone()),
                    _ => {}
                }
            }
        }
        shape
    }

    /// True when the type marks which fields are concise or always sent.
    pub fn marked(&self) -> bool {
        !self.always.is_empty() || !self.concise.is_empty()
    }

    /// What `detail: concise` sends, in alphabetical order.
    pub fn concise_fields(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .fields
            .iter()
            .filter(|f| self.always.contains(f) || self.concise.contains(f))
            .map(String::as_str)
            .collect();
        out.sort_unstable();
        out
    }
}

/// A record type whose shape QED reads once.
pub trait Selectable: JsonSchema {
    fn shape() -> &'static Shape;
}

/// Implement [`Selectable`] for record types, each reading its shape once.
#[macro_export]
macro_rules! selectable {
    ($($t:ty),+ $(,)?) => {$(
        impl $crate::select::Selectable for $t {
            fn shape() -> &'static $crate::select::Shape {
                static SHAPE: std::sync::OnceLock<$crate::select::Shape> = std::sync::OnceLock::new();
                SHAPE.get_or_init($crate::select::Shape::of::<$t>)
            }
        }
    )+};
}

/// Which fields an answer carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Every field.
    Full,
    /// The fields marked `concise` or `always`.
    Concise,
    /// These fields of each record, and those marked `always`.
    Only(BTreeSet<String>),
}

impl Pick {
    /// What `fields`, a comma-separated list, asks of records shaped as `shape`: every field when
    /// it is missing or empty. A name the record does not have is refused with the list of those
    /// it has.
    pub fn fields(list: Option<&str>, shape: &Shape) -> Result<Pick, ApiError> {
        let list = list.unwrap_or_default();
        // A character is at most 4 bytes, so a short value needs no count.
        if list.len() > MAX_FIELDS && list.chars().count() > MAX_FIELDS {
            return Err(ApiError::bad_request(
                format!(
                    "fields is {} characters long; QED reads at most {MAX_FIELDS}.",
                    list.chars().count()
                ),
                format!(
                    "Name each field once, comma-separated. A {} has: {}.",
                    shape.record,
                    shape.fields.join(", ")
                ),
            ));
        }
        let names: BTreeSet<String> = list
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from)
            .collect();
        if names.is_empty() {
            return Ok(Pick::Full);
        }
        if let Some(bad) = names.iter().find(|n| !shape.fields.contains(n)) {
            return Err(unknown(bad, shape));
        }
        Ok(Pick::Only(names))
    }

    /// What a request body's `fields` asks of records shaped as `shape`: a string as
    /// [`Pick::fields`] reads it, or an array of names. An array names each field once, without
    /// commas; an empty array asks for the fields every answer keeps and no others.
    pub fn from_body<T>(fields: &Option<FieldNames<T>>, shape: &Shape) -> Result<Pick, ApiError> {
        let names = match fields.as_ref().map(|f| &f.form) {
            None => return Ok(Pick::Full),
            Some(Form::Text(t)) => return Pick::fields(Some(t), shape),
            Some(Form::Names(n)) => n,
        };
        let listed = format!(
            "Name each field once, such as [\"name\", \"statement\"]. A {} has: {}.",
            shape.record,
            shape.fields.join(", ")
        );
        if names.len() > shape.fields.len() {
            return Err(ApiError::bad_request(
                format!(
                    "fields names {} fields; a {} has {}.",
                    names.len(),
                    shape.record,
                    shape.fields.len()
                ),
                listed,
            ));
        }
        if names.iter().any(|n| n.trim().is_empty()) {
            return Err(ApiError::bad_request("fields holds an empty name.", listed));
        }
        let mut seen = BTreeSet::new();
        if let Some(twice) = names.iter().find(|n| !seen.insert(n.as_str())) {
            return Err(ApiError::bad_request(
                format!("fields names {} twice.", crate::util::clip(twice, 60)),
                listed,
            ));
        }
        if let Some(bad) = names.iter().find(|n| n.contains(',')) {
            return Err(ApiError::bad_request(
                format!(
                    "The name {} in fields holds a comma.",
                    crate::util::clip(bad, 60)
                ),
                format!(
                    "Send each field as its own name in the array, or the whole list as one comma-separated string. {listed}"
                ),
            ));
        }
        if let Some(bad) = names.iter().find(|n| !shape.fields.contains(n)) {
            return Err(unknown(bad, shape));
        }
        Ok(Pick::Only(names.iter().cloned().collect()))
    }

    /// What MCP's `detail` asks for, `default` when it is missing. The tool's input schema has
    /// already refused any other value.
    pub fn detail(detail: Option<&str>, default: Pick) -> Pick {
        match detail {
            Some("concise") => Pick::Concise,
            Some("full") => Pick::Full,
            _ => default,
        }
    }

    /// Whether an object shaped as `shape` keeps `field`. `fields` trims records only;
    /// `detail: concise` trims every type that marks its fields.
    pub fn keeps(&self, shape: &Shape, field: &str) -> bool {
        let marked =
            |f: &str| shape.always.iter().any(|a| a == f) || shape.concise.iter().any(|c| c == f);
        match self {
            Pick::Full => true,
            Pick::Concise => !shape.marked() || marked(field),
            Pick::Only(names) => {
                shape.record.is_empty()
                    || names.contains(field)
                    || shape.always.iter().any(|a| a == field)
            }
        }
    }

    /// Keep the picked fields of `value`, an object shaped as `shape`.
    pub fn apply(&self, shape: &Shape, value: &mut Value) {
        if *self == Pick::Full {
            return;
        }
        if let Value::Object(o) = value {
            o.retain(|k, _| self.keeps(shape, k));
        }
    }

    /// [`Pick::apply`] to each object of the array `value`. An item that carries `error` is a
    /// batch's answer for a reference QED could not read, and stays whole.
    pub fn apply_each(&self, shape: &Shape, value: &mut Value) {
        if let Value::Array(items) = value {
            for item in items.iter_mut().filter(|i| i.get("error").is_none()) {
                self.apply(shape, item);
            }
        }
    }

    /// [`Pick::apply_each`] to the array at `key` of the object `value`, when it has one.
    pub fn apply_in(&self, shape: &Shape, value: &mut Value, key: &str) {
        if let Some(items) = value.get_mut(key) {
            self.apply_each(shape, items);
        }
    }
}

/// The error for a name that is not a field of records shaped as `shape`.
fn unknown(bad: &str, shape: &Shape) -> ApiError {
    let always = if shape.always.is_empty() {
        String::new()
    } else {
        format!(" {} come in every answer.", words(&shape.always))
    };
    ApiError::bad_request(
        format!(
            "There is no field {} in a {}.",
            crate::util::clip(bad, 60),
            shape.record
        ),
        format!(
            "fields takes a comma-separated list of: {}.{always}",
            shape.fields.join(", ")
        ),
    )
    .suggest(near(bad, &shape.fields))
}

/// `a, b and c`.
pub fn words<S: AsRef<str>>(names: &[S]) -> String {
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Up to three names close to `name`: one holds the other, or they differ in at most two letters.
/// Names whose lengths in characters differ by more than two cannot be two edits apart, so the
/// edit distance runs only on names of about the same length as the field names.
fn near(name: &str, names: &[String]) -> Vec<Value> {
    // Every name holds the empty one; none is close to it.
    if name.trim().is_empty() {
        return vec![];
    }
    let len = name.chars().count();
    names
        .iter()
        .filter(|n| {
            n.contains(name)
                || name.contains(n.as_str())
                || (len.abs_diff(n.chars().count()) <= 2 && distance(name, n) <= 2)
        })
        .take(3)
        .map(|n| Value::String(n.clone()))
        .collect()
}

/// The edit distance between two short names.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = if ca == *cb {
                prev
            } else {
                1 + prev.min(row[j]).min(cur)
            };
            prev = cur;
        }
    }
    row[b.len()]
}

/// The `fields` of a request body: a comma-separated string, as the query parameter takes it, or
/// an array of the field names of a `T` record. Its schema lists those names. [`Pick::from_body`]
/// reads it.
#[derive(Debug, Clone)]
pub struct FieldNames<T> {
    form: Form,
    record: PhantomData<T>,
}

/// The form `fields` came in.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Form {
    Text(String),
    Names(Vec<String>),
}

impl<'de, T> Deserialize<'de> for FieldNames<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let form = Form::deserialize(d).map_err(|_| {
            serde::de::Error::custom("fields must be a string or an array of field names")
        })?;
        Ok(FieldNames {
            form,
            record: PhantomData,
        })
    }
}

impl<T: Selectable> JsonSchema for FieldNames<T> {
    fn schema_name() -> Cow<'static, str> {
        format!("FieldsOf{}", T::schema_name()).into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let shape = T::shape();
        let always = if shape.always.is_empty() {
            String::new()
        } else {
            format!(" {} come in every answer.", words(&shape.always))
        };
        json_schema!({
            "description": format!("The fields of each {} to send: a comma-separated string or an array of names. Every field when left out; an empty array sends only the fields every answer keeps.{always}", shape.record),
            "anyOf": [
                {"type": "string", "maxLength": MAX_FIELDS},
                {"type": "array", "uniqueItems": true, "maxItems": shape.fields.len(), "items": {"type": "string", "enum": shape.fields}}
            ]
        })
    }
}

/// What a published schema requires of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Required {
    /// As generated: the answer carries every field.
    AsGenerated,
    /// `fields` may leave out any field of a record but those marked `always`.
    Fields,
    /// `detail: concise` leaves out the fields marked neither `concise` nor `always`.
    Detail,
}

/// Turn the marks of `schema` into `required` as `rule` says, and remove them, at every level.
pub fn publish(schema: &mut Value, rule: Required) {
    match schema {
        Value::Object(o) => {
            if let Some(Value::Object(props)) = o.get("properties") {
                let marked = |want: &[&str]| -> BTreeSet<String> {
                    props
                        .iter()
                        .filter(|(_, s)| {
                            s.get(DETAIL)
                                .and_then(|d| d.as_str())
                                .is_some_and(|d| want.contains(&d))
                        })
                        .map(|(k, _)| k.clone())
                        .collect()
                };
                let keep = match rule {
                    Required::Fields if o.contains_key(RECORD) => Some(marked(&["always"])),
                    Required::Detail => {
                        Some(marked(&["always", "concise"])).filter(|k| !k.is_empty())
                    }
                    _ => None,
                };
                if let Some(keep) = keep {
                    let required: Vec<Value> = o
                        .get("required")
                        .and_then(|r| r.as_array())
                        .map(|r| {
                            r.iter()
                                .filter(|n| n.as_str().is_some_and(|n| keep.contains(n)))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    if required.is_empty() {
                        o.remove("required");
                    } else {
                        o.insert("required".into(), Value::Array(required));
                    }
                }
            }
            o.remove(RECORD);
            o.remove(DETAIL);
            for v in o.values_mut() {
                publish(v, rule);
            }
        }
        Value::Array(a) => {
            for v in a {
                publish(v, rule);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::JsonSchema;
    use serde::Serialize;
    use serde_json::json;

    #[derive(Serialize, JsonSchema)]
    #[schemars(extend("x-record" = "thing"))]
    struct Thing {
        #[schemars(extend("x-detail" = "always"))]
        status: String,
        #[schemars(extend("x-detail" = "concise"))]
        name: String,
        extra: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(extend("x-detail" = "always"))]
        score: Option<f64>,
    }

    #[derive(Serialize, JsonSchema)]
    struct Matched {
        #[serde(flatten)]
        thing: Thing,
        #[schemars(extend("x-detail" = "always"))]
        how: String,
    }

    #[derive(Serialize, JsonSchema)]
    struct Plain {
        a: String,
        b: String,
    }

    crate::selectable!(Thing);

    #[test]
    fn the_shape_comes_from_the_marks() {
        let s = Shape::of::<Thing>();
        assert_eq!(s.record, "thing");
        assert_eq!(s.fields, ["extra", "name", "score", "status"]);
        assert_eq!(s.always, ["score", "status"]);
        assert_eq!(s.concise, ["name"]);
        assert_eq!(s.concise_fields(), ["name", "score", "status"]);
        // A flattened record keeps its marks inside the type that flattens it.
        let m = Shape::of::<Matched>();
        assert_eq!(m.record, "thing");
        assert_eq!(m.fields, ["extra", "how", "name", "score", "status"]);
        assert_eq!(m.always, ["how", "score", "status"]);
        assert!(!Shape::of::<Plain>().marked());
    }

    #[test]
    fn fields_keep_what_they_name_and_what_is_always_sent() {
        let s = Shape::of::<Thing>();
        let mut v = json!({"status": "verified", "name": "n", "extra": "e", "score": 1.0});
        let p = Pick::fields(Some(" extra ,,"), &s).expect("known");
        p.apply(&s, &mut v);
        assert_eq!(v, json!({"status": "verified", "extra": "e", "score": 1.0}));
        let mut v = json!({"status": "verified", "name": "n", "extra": "e"});
        Pick::Concise.apply(&s, &mut v);
        assert_eq!(v, json!({"status": "verified", "name": "n"}));
        assert_eq!(Pick::fields(Some(""), &s).expect("empty"), Pick::Full);
        assert_eq!(Pick::fields(None, &s).expect("none"), Pick::Full);
        // Concise leaves a type without marks whole; fields leave a type that is not a record whole.
        let plain = Shape::of::<Plain>();
        let mut v = json!({"a": 1, "b": 2});
        Pick::Concise.apply(&plain, &mut v);
        Pick::Only(["a".to_string()].into()).apply(&plain, &mut v);
        assert_eq!(v, json!({"a": 1, "b": 2}));
    }

    #[test]
    fn an_unknown_field_names_every_field_and_the_near_ones() {
        let s = Shape::of::<Thing>();
        let e = Pick::fields(Some("name,stats"), &s).expect_err("unknown");
        assert_eq!(e.code, "bad_request");
        assert_eq!(e.message, "There is no field stats in a thing.");
        assert_eq!(
            e.next,
            "fields takes a comma-separated list of: extra, name, score, status. score and status come in every answer."
        );
        assert_eq!(e.did_you_mean(), [json!("status")]);
    }

    #[test]
    fn a_long_fields_value_is_refused_before_any_matching() {
        let s = Shape::of::<Thing>();
        // One unknown name of 2 MB: refused by its length, without an edit distance.
        let huge = "x".repeat(2_000_000);
        let e = Pick::fields(Some(&huge), &s).expect_err("too long");
        assert_eq!(
            e.message,
            "fields is 2000000 characters long; QED reads at most 1000."
        );
        // The bound counts characters, as the schema's maxLength does.
        let wide = "é".repeat(MAX_FIELDS);
        let e = Pick::fields(Some(&wide), &s).expect_err("unknown, not too long");
        assert!(e.message.starts_with("There is no field"), "{}", e.message);
        assert!(e.message.len() < 200 && e.next.contains("extra, name, score, status"));
        // Just under the bound, an unknown name is echoed cut short and matched cheaply.
        let long = "y".repeat(MAX_FIELDS);
        let e = Pick::fields(Some(&long), &s).expect_err("unknown");
        assert!(e.message.len() < 120, "{}", e.message);
        assert!(e.did_you_mean().is_empty());
    }

    #[test]
    fn body_fields_take_a_string_or_an_array() {
        let s = Shape::of::<Thing>();
        let pick = |v: Value| {
            let f: Option<FieldNames<Thing>> = serde_json::from_value(v).expect("fields");
            Pick::from_body(&f, &s)
        };
        let names = |n: &[&str]| Pick::Only(n.iter().map(|x| x.to_string()).collect());
        assert_eq!(
            pick(json!("name, extra")).expect("string"),
            names(&["name", "extra"])
        );
        assert_eq!(
            pick(json!(["name", "extra"])).expect("array"),
            names(&["name", "extra"])
        );
        assert_eq!(pick(json!(null)).expect("none"), Pick::Full);
        // An empty array names no field beyond those always sent.
        assert_eq!(pick(json!([])).expect("empty"), names(&[]));
        let e = pick(json!(["name,extra"])).expect_err("a comma in a name");
        assert_eq!(e.message, "The name name,extra in fields holds a comma.");
        let e = pick(json!(vec!["name"; 5])).expect_err("more names than fields");
        assert_eq!(e.message, "fields names 5 fields; a thing has 4.");
        let e = pick(json!(["nmae"])).expect_err("unknown");
        assert_eq!(e.did_you_mean(), [json!("name")]);
        // An empty name is its own error, with no field offered as close (review round 4, R4-2).
        for empty in [json!([""]), json!(["name", "  "])] {
            let e = pick(empty).expect_err("an empty name");
            assert_eq!(e.message, "fields holds an empty name.");
            assert!(e.did_you_mean().is_empty());
            assert!(e.next.contains("extra, name, score, status"), "{}", e.next);
        }
        // Each field once, as the schema's uniqueItems says.
        let e = pick(json!(["name", "extra", "name"])).expect_err("a name twice");
        assert_eq!(e.message, "fields names name twice.");
        assert!(near("", &["status".to_string()]).is_empty());
        assert!(serde_json::from_value::<FieldNames<Thing>>(json!(3)).is_err());
        let schema = crate::openapi::marked::<FieldNames<Thing>>(Contract::Deserialize);
        assert_eq!(
            schema["anyOf"][1]["items"]["enum"],
            json!(["extra", "name", "score", "status"])
        );
        assert_eq!(schema["anyOf"][1]["maxItems"], 4);
        assert_eq!(schema["anyOf"][1]["uniqueItems"], true);
    }

    #[test]
    fn a_batch_item_with_an_error_stays_whole() {
        let s = Shape::of::<Thing>();
        let mut v = json!([{"status": "verified", "name": "n"}, {"error": {"code": "not_found"}}]);
        Pick::Only(BTreeSet::new()).apply_each(&s, &mut v);
        assert_eq!(
            v,
            json!([{"status": "verified"}, {"error": {"code": "not_found"}}])
        );
    }

    #[test]
    fn published_schemas_state_the_marks_as_required_and_drop_them() {
        let raw = crate::openapi::marked::<Matched>(Contract::Serialize);
        let required = |rule| {
            let mut v = raw.clone();
            publish(&mut v, rule);
            assert!(!v.to_string().contains("x-detail") && !v.to_string().contains("x-record"));
            let mut r: Vec<String> = v["required"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            r.sort();
            r
        };
        assert_eq!(
            required(Required::AsGenerated),
            ["extra", "how", "name", "status"]
        );
        // score is never required: it is left out when there is none.
        assert_eq!(required(Required::Detail), ["how", "name", "status"]);
        // Matched flattens a record, so it is one too: fields require only what is always sent.
        assert_eq!(required(Required::Fields), ["how", "status"]);
        let mut v = crate::openapi::marked::<Plain>(Contract::Serialize);
        publish(&mut v, Required::Fields);
        assert_eq!(v["required"], json!(["a", "b"]));
        let mut v = crate::openapi::marked::<Thing>(Contract::Serialize);
        publish(&mut v, Required::Fields);
        assert_eq!(v["required"], json!(["status"]));
    }

    #[test]
    fn near_names_and_distance() {
        assert_eq!(distance("verified_at", "verified_at"), 0);
        assert_eq!(distance("stats", "status"), 1);
        let names: Vec<String> = [
            "first_verified_at",
            "last_verified_at",
            "checked_at",
            "name",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            near("verified_at", &names),
            [json!("first_verified_at"), json!("last_verified_at")]
        );
        assert!(near("zzz", &names).is_empty());
        // Lengths count characters, as the edit distance does: two edits from status.
        let fields = vec!["status".to_string()];
        assert_eq!(near("s→a→us", &fields), [json!("status")]);
    }
}
