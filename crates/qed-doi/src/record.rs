//! What a QED DOI names, and the DataCite metadata for it (ADR 0002).
//!
//! The DOI names QED's verification record of an entry. QED is the record's creator and publisher.
//! The work's authors and its repository at the commit are related items, never creators.

use std::fmt;

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::DoiError;
use crate::suffix::{arxiv_doi, parse_related_doi};

pub const SCHEMA_VERSION: &str = "http://datacite.org/schema/kernel-4";
pub const PUBLISHER: &str = "QED";
pub const RESOURCE_TYPE_GENERAL: &str = "Dataset";
pub const RESOURCE_TYPE: &str = "Lean 4 verification record";

/// QED's record metadata is CC0 1.0. It describes a verification; the work keeps its own licence,
/// which its repository at the commit states.
pub const RECORD_RIGHTS: Rights = Rights {
    rights: "Creative Commons Zero v1.0 Universal",
    rights_uri: "https://creativecommons.org/publicdomain/zero/1.0/legalcode",
    rights_identifier: "CC0-1.0",
    rights_identifier_scheme: "SPDX",
    scheme_uri: "https://spdx.org/licenses/",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// A theorem page; `EntryRef::id` is `theorems.id`.
    Theorem,
    /// A verified project version; `EntryRef::id` is `projects.id`.
    ProjectVersion,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Theorem => "theorem",
            EntryKind::ProjectVersion => "project_version",
        }
    }

    pub fn parse(value: &str) -> Option<EntryKind> {
        match value {
            "theorem" => Some(EntryKind::Theorem),
            "project_version" => Some(EntryKind::ProjectVersion),
            _ => None,
        }
    }
}

/// One entry that can have a DOI. `subject` separates what one DOI may name: the statement's
/// SHA-256 for a theorem (a changed statement is a new entry), the full commit hash for a project
/// version. A re-check of the same subject keeps the DOI.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntryRef {
    pub kind: EntryKind,
    pub id: Uuid,
    pub subject: String,
}

impl fmt::Display for EntryRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} at {}", self.kind.as_str(), self.id, self.subject)
    }
}

/// The statuses of `theorems.status`. Only `Verified` and `Conditional` passed a QED verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryStatus {
    Verified,
    Conditional,
    Failed,
    Pending,
    Incomplete,
}

impl EntryStatus {
    pub fn parse(value: &str) -> Option<EntryStatus> {
        match value {
            "verified" => Some(EntryStatus::Verified),
            "conditional" => Some(EntryStatus::Conditional),
            "failed" => Some(EntryStatus::Failed),
            "pending" => Some(EntryStatus::Pending),
            "incomplete" => Some(EntryStatus::Incomplete),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EntryStatus::Verified => "verified",
            EntryStatus::Conditional => "conditional",
            EntryStatus::Failed => "failed",
            EntryStatus::Pending => "pending",
            EntryStatus::Incomplete => "incomplete",
        }
    }

    /// A DOI is permanent, so only an entry that passed a QED verification gets one.
    pub fn ensure_verified(self) -> Result<(), DoiError> {
        match self {
            EntryStatus::Verified | EntryStatus::Conditional => Ok(()),
            other => Err(DoiError::NotVerified {
                status: other.as_str().to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    Person,
    Organisation,
}

/// An author of the work as its source names them. Free text from a source is never an identity,
/// so the kind is set only when QED knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    pub kind: Option<NameKind>,
}

/// The project at the commit QED verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub name: String,
    /// `https://github.com/leanprover-community/mathlib4/tree/<commit>`: the source at the commit.
    pub url_at_commit: String,
    pub commit: String,
    pub authors: Vec<Author>,
}

/// A paper the entry formalizes or accompanies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Paper {
    Doi(String),
    Arxiv(String),
}

/// Another work the record refers to, such as the project's own DOI or documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    Doi(String),
    Url(String),
}

/// QED's own agent, for a formalization QED made itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub name: String,
    pub model: String,
}

/// What the worker knows about an entry when its DOI is registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRecord {
    pub status: EntryStatus,
    /// The full Lean name for a theorem, the project's name for a project version.
    pub name: String,
    /// The Lean statement QED checked. Required for a theorem.
    pub statement: Option<String>,
    /// Axioms other than `propext`, `Classical.choice` and `Quot.sound`. Named for a conditional
    /// entry.
    pub extra_axioms: Vec<String>,
    pub work: Work,
    /// The day of the first passing verification of this subject.
    pub first_verified: NaiveDate,
    /// Field ids such as `mathematics/number-theory`.
    pub fields: Vec<String>,
    pub papers: Vec<Paper>,
    pub references: Vec<Reference>,
    /// For a theorem: the DOI of the project version it was verified in, when that has one.
    pub part_of: Option<String>,
    pub formalized_by: Option<Agent>,
}

// DataCite's JSON. Field names follow https://support.datacite.org/docs/datacite-xml-to-json-mapping.

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Attributes {
    pub doi: String,
    pub event: &'static str,
    pub url: String,
    pub schema_version: &'static str,
    pub creators: Vec<Creator>,
    pub titles: Vec<Title>,
    pub publisher: Publisher,
    pub publication_year: i32,
    pub types: Types,
    pub dates: Vec<DateValue>,
    pub language: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub descriptions: Vec<Description>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subjects: Vec<Subject>,
    pub rights_list: Vec<Rights>,
    pub related_identifiers: Vec<RelatedIdentifier>,
    pub related_items: Vec<RelatedItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Creator {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_type: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Title {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Publisher {
    pub name: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Types {
    pub resource_type_general: &'static str,
    pub resource_type: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DateValue {
    pub date: String,
    pub date_type: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Description {
    pub description: String,
    pub description_type: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Subject {
    pub subject: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rights {
    pub rights: &'static str,
    pub rights_uri: &'static str,
    pub rights_identifier: &'static str,
    pub rights_identifier_scheme: &'static str,
    pub scheme_uri: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedIdentifier {
    pub related_identifier: String,
    pub related_identifier_type: &'static str,
    pub relation_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_type_general: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedItem {
    pub related_item_type: &'static str,
    pub relation_type: &'static str,
    pub related_item_identifier: RelatedItemIdentifier,
    pub creators: Vec<Creator>,
    pub titles: Vec<Title>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedItemIdentifier {
    pub related_item_identifier: String,
    pub related_item_identifier_type: &'static str,
}

/// The metadata to register, and the related works left out because their identifiers were not
/// valid. A bad paper id in a source does not hold up a DOI; the worker logs what was skipped.
#[derive(Debug, Clone)]
pub struct Mapped {
    pub attributes: Attributes,
    pub skipped: Vec<DoiError>,
}

/// `https://qedsquare.com/doi/10.82995/qed.2612.k7q2m`: where every QED DOI resolves (ADR 0002).
pub fn landing_url(origin: &str, doi: &str) -> String {
    format!("{}/doi/{doi}", origin.trim_end_matches('/'))
}

/// DataCite's metadata for `entry`'s DOI. Refuses anything that did not pass a QED verification.
pub fn datacite_attributes(
    doi: &str,
    origin: &str,
    entry: &EntryRef,
    record: &EntryRecord,
) -> Result<Mapped, DoiError> {
    record.status.ensure_verified()?;
    let missing = |field| DoiError::IncompleteRecord {
        doi: doi.to_string(),
        field,
    };
    if record.name.trim().is_empty() {
        return Err(missing("name"));
    }
    if record.work.name.trim().is_empty() {
        return Err(missing("work.name"));
    }
    if !is_commit(&record.work.commit) {
        return Err(missing("work.commit (40 or 64 hexadecimal digits)"));
    }
    if !record.work.url_at_commit.starts_with("https://") {
        return Err(missing("work.url_at_commit (an https URL)"));
    }
    if entry.kind == EntryKind::ProjectVersion
        && !entry.subject.eq_ignore_ascii_case(&record.work.commit)
    {
        return Err(missing("work.commit equal to the commit the DOI names"));
    }
    let statement = match entry.kind {
        EntryKind::Theorem => match record.statement.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => Some(s),
            _ => return Err(missing("statement")),
        },
        EntryKind::ProjectVersion => None,
    };
    if record.status == EntryStatus::Conditional && record.extra_axioms.is_empty() {
        return Err(missing("extra_axioms of a conditional entry"));
    }

    let short_commit = &record.work.commit[..12];
    let date = record.first_verified.format("%Y-%m-%d").to_string();
    let day = record.first_verified.format("%-d %b %Y").to_string();

    let title = match entry.kind {
        EntryKind::Theorem => format!(
            "QED verification of {} in {}",
            record.name, record.work.name
        ),
        EntryKind::ProjectVersion => {
            format!("QED verification of {} at {short_commit}", record.work.name)
        }
    };

    let mut abstract_text = match entry.kind {
        EntryKind::Theorem => format!(
            "QED's record of its verification of the Lean 4 theorem {} in {}, at commit {}.",
            record.name, record.work.name, record.work.commit
        ),
        EntryKind::ProjectVersion => format!(
            "QED's record of its verification of {} at commit {}. The record lists each theorem's statement, its axioms and the kernels that accepted it.",
            record.work.name, record.work.commit
        ),
    };
    abstract_text.push_str(&format!(
        " QED built the project in a sandbox, exported the compiled environment, replayed it in every kernel QED runs and checked the axioms. First verified on {day}."
    ));
    if record.status == EntryStatus::Conditional {
        abstract_text.push_str(&format!(
            " The result depends on axioms beyond Lean's standard three: {}.",
            record.extra_axioms.join(", ")
        ));
    }
    if let Some(agent) = &record.formalized_by {
        abstract_text.push_str(&format!(
            " QED's agent {} wrote this formalization with the model {}.",
            agent.name, agent.model
        ));
    }
    abstract_text.push_str(match entry.kind {
        EntryKind::Theorem => {
            " QED checked the Lean statement and nothing about its informal meaning."
        }
        EntryKind::ProjectVersion => {
            " QED checked the Lean statements and nothing about their informal meaning."
        }
    });

    let mut descriptions = vec![Description {
        description: abstract_text,
        description_type: "Abstract",
    }];
    if let Some(statement) = statement {
        descriptions.push(Description {
            description: statement.to_string(),
            description_type: "TechnicalInfo",
        });
    }

    let mut creators = vec![Creator {
        name: PUBLISHER.to_string(),
        name_type: Some("Organizational"),
    }];
    if let Some(agent) = &record.formalized_by {
        creators.push(Creator {
            name: format!("{} ({})", agent.name, agent.model),
            name_type: None,
        });
    }

    let mut skipped = Vec::new();
    let mut related = vec![RelatedIdentifier {
        related_identifier: record.work.url_at_commit.clone(),
        related_identifier_type: "URL",
        relation_type: "IsDerivedFrom",
        resource_type_general: Some("Software"),
    }];
    for paper in &record.papers {
        let (parsed, kind) = match paper {
            Paper::Doi(d) => (parse_related_doi(d), None),
            Paper::Arxiv(id) => (arxiv_doi(id), Some("Preprint")),
        };
        match parsed {
            Ok(d) => related.push(RelatedIdentifier {
                related_identifier: d,
                related_identifier_type: "DOI",
                relation_type: "IsSupplementTo",
                resource_type_general: kind,
            }),
            Err(e) => skipped.push(e),
        }
    }
    for reference in &record.references {
        match reference {
            Reference::Doi(d) => match parse_related_doi(d) {
                Ok(d) => related.push(RelatedIdentifier {
                    related_identifier: d,
                    related_identifier_type: "DOI",
                    relation_type: "References",
                    resource_type_general: None,
                }),
                Err(e) => skipped.push(e),
            },
            Reference::Url(u) if u.starts_with("https://") && !u.contains(char::is_whitespace) => {
                related.push(RelatedIdentifier {
                    related_identifier: u.clone(),
                    related_identifier_type: "URL",
                    relation_type: "References",
                    resource_type_general: None,
                })
            }
            Reference::Url(u) => skipped.push(DoiError::IncompleteRecord {
                doi: doi.to_string(),
                field: if u.is_empty() {
                    "references (an empty URL)"
                } else {
                    "references (a URL that is not https)"
                },
            }),
        }
    }
    if let Some(parent) = &record.part_of {
        match parse_related_doi(parent) {
            Ok(d) => related.push(RelatedIdentifier {
                related_identifier: d,
                related_identifier_type: "DOI",
                relation_type: "IsPartOf",
                resource_type_general: Some(RESOURCE_TYPE_GENERAL),
            }),
            Err(e) => skipped.push(e),
        }
    }

    let work = RelatedItem {
        related_item_type: "Software",
        relation_type: "IsDerivedFrom",
        related_item_identifier: RelatedItemIdentifier {
            related_item_identifier: record.work.url_at_commit.clone(),
            related_item_identifier_type: "URL",
        },
        creators: record
            .work
            .authors
            .iter()
            .filter(|a| !a.name.trim().is_empty())
            .map(|a| Creator {
                name: a.name.trim().to_string(),
                name_type: a.kind.map(|k| match k {
                    NameKind::Person => "Personal",
                    NameKind::Organisation => "Organizational",
                }),
            })
            .collect(),
        titles: vec![Title {
            title: record.work.name.clone(),
        }],
    };

    let attributes = Attributes {
        doi: doi.to_string(),
        event: "publish",
        url: landing_url(origin, doi),
        schema_version: SCHEMA_VERSION,
        creators,
        titles: vec![Title { title }],
        publisher: Publisher { name: PUBLISHER },
        publication_year: record.first_verified.year(),
        types: Types {
            resource_type_general: RESOURCE_TYPE_GENERAL,
            resource_type: RESOURCE_TYPE,
        },
        dates: vec![DateValue {
            date,
            date_type: "Issued",
        }],
        language: "en",
        version: match entry.kind {
            EntryKind::ProjectVersion => Some(record.work.commit.clone()),
            EntryKind::Theorem => None,
        },
        descriptions,
        subjects: record
            .fields
            .iter()
            .filter(|f| !f.trim().is_empty())
            .map(|f| Subject { subject: f.clone() })
            .collect(),
        rights_list: vec![RECORD_RIGHTS],
        related_identifiers: related,
        related_items: vec![work],
    };
    Ok(Mapped {
        attributes,
        skipped,
    })
}

fn is_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}
