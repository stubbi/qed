//! The metadata QED sends, checked against the fields and controlled lists of DataCite Metadata
//! Schema 4 (https://datacite-metadata-schema.readthedocs.io/en/4.6/) and ADR 0002.

mod support;

use qed_doi::{EntryStatus, Paper, datacite_attributes};
use serde_json::{Value, json};
use support::*;

const DOI: &str = "10.82995/qed.2612.k7q2m";

// datacite-resourceType-v4.xsd (4.6)
const RESOURCE_TYPE_GENERAL: &[&str] = &[
    "Audiovisual",
    "Award",
    "Book",
    "BookChapter",
    "Collection",
    "ComputationalNotebook",
    "ConferencePaper",
    "ConferenceProceeding",
    "DataPaper",
    "Dataset",
    "Dissertation",
    "Event",
    "Image",
    "Instrument",
    "InteractiveResource",
    "Journal",
    "JournalArticle",
    "Model",
    "OutputManagementPlan",
    "PeerReview",
    "PhysicalObject",
    "Preprint",
    "Project",
    "Report",
    "Service",
    "Software",
    "Sound",
    "Standard",
    "StudyRegistration",
    "Text",
    "Workflow",
    "Other",
];
// datacite-relationType-v4.xsd
const RELATION_TYPE: &[&str] = &[
    "IsCitedBy",
    "Cites",
    "IsSupplementTo",
    "IsSupplementedBy",
    "IsContinuedBy",
    "Continues",
    "IsDescribedBy",
    "Describes",
    "HasMetadata",
    "IsMetadataFor",
    "HasVersion",
    "IsVersionOf",
    "IsNewVersionOf",
    "IsPreviousVersionOf",
    "IsPartOf",
    "HasPart",
    "IsPublishedIn",
    "IsReferencedBy",
    "References",
    "IsDocumentedBy",
    "Documents",
    "IsCompiledBy",
    "Compiles",
    "IsVariantFormOf",
    "IsOriginalFormOf",
    "IsIdenticalTo",
    "IsReviewedBy",
    "Reviews",
    "IsDerivedFrom",
    "IsSourceOf",
    "IsRequiredBy",
    "Requires",
    "IsObsoletedBy",
    "Obsoletes",
    "IsCollectedBy",
    "Collects",
    "HasTranslation",
    "IsTranslationOf",
];
// datacite-relatedIdentifierType-v4.xsd
const RELATED_IDENTIFIER_TYPE: &[&str] = &[
    "ARK", "arXiv", "bibcode", "CSTR", "DOI", "EAN13", "EISSN", "Handle", "IGSN", "ISBN", "ISSN",
    "ISTC", "LISSN", "LSID", "PMID", "PURL", "RRID", "UPC", "URL", "URN", "w3id",
];
const NAME_TYPE: &[&str] = &["Organizational", "Personal"];
const DATE_TYPE: &[&str] = &[
    "Accepted",
    "Available",
    "Copyrighted",
    "Collected",
    "Coverage",
    "Created",
    "Issued",
    "Submitted",
    "Updated",
    "Valid",
    "Withdrawn",
    "Other",
];
const DESCRIPTION_TYPE: &[&str] = &[
    "Abstract",
    "Methods",
    "SeriesInformation",
    "TableOfContents",
    "TechnicalInfo",
    "Other",
];

fn json_of(record: &qed_doi::EntryRecord, entry: &qed_doi::EntryRef) -> Value {
    let mapped = datacite_attributes(DOI, "https://qedsquare.com", entry, record).unwrap();
    serde_json::to_value(&mapped.attributes).unwrap()
}

fn strings<'a>(v: &'a Value, path: &[&str]) -> Vec<&'a str> {
    fn walk<'a>(v: &'a Value, path: &[&str], out: &mut Vec<&'a str>) {
        match (v, path.split_first()) {
            (Value::Array(items), _) => items.iter().for_each(|i| walk(i, path, out)),
            (Value::String(s), None) => out.push(s),
            (Value::Object(m), Some((k, rest))) => {
                if let Some(next) = m.get(*k) {
                    walk(next, rest, out)
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, path, &mut out);
    out
}

/// Every value from a controlled list is in its list, and the mandatory properties are there.
fn assert_schema_4(v: &Value) {
    for key in [
        "doi",
        "url",
        "creators",
        "titles",
        "publisher",
        "publicationYear",
        "types",
    ] {
        assert!(v.get(key).is_some(), "mandatory property {key} is missing");
    }
    assert_eq!(v["schemaVersion"], "http://datacite.org/schema/kernel-4");
    assert_eq!(v["event"], "publish");
    assert!(qed_doi::is_doi(v["doi"].as_str().unwrap()));
    assert!(v["publicationYear"].is_i64());
    assert!(!strings(v, &["creators", "name"]).is_empty());
    assert!(!strings(v, &["titles", "title"]).is_empty());
    assert!(!v["publisher"]["name"].as_str().unwrap().is_empty());
    let check = |path: &[&str], list: &[&str]| {
        for value in strings(v, path) {
            assert!(
                list.contains(&value),
                "{value} is not in DataCite's list for {path:?}"
            );
        }
    };
    check(&["types", "resourceTypeGeneral"], RESOURCE_TYPE_GENERAL);
    check(&["creators", "nameType"], NAME_TYPE);
    check(&["dates", "dateType"], DATE_TYPE);
    check(&["descriptions", "descriptionType"], DESCRIPTION_TYPE);
    check(&["relatedIdentifiers", "relationType"], RELATION_TYPE);
    check(
        &["relatedIdentifiers", "relatedIdentifierType"],
        RELATED_IDENTIFIER_TYPE,
    );
    check(
        &["relatedIdentifiers", "resourceTypeGeneral"],
        RESOURCE_TYPE_GENERAL,
    );
    check(&["relatedItems", "relatedItemType"], RESOURCE_TYPE_GENERAL);
    check(&["relatedItems", "relationType"], RELATION_TYPE);
    check(
        &[
            "relatedItems",
            "relatedItemIdentifier",
            "relatedItemIdentifierType",
        ],
        RELATED_IDENTIFIER_TYPE,
    );
    check(&["relatedItems", "creators", "nameType"], NAME_TYPE);
    for date in strings(v, &["dates", "date"]) {
        assert!(
            chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok(),
            "{date}"
        );
    }
    for related in v["relatedIdentifiers"].as_array().unwrap() {
        let id = related["relatedIdentifier"].as_str().unwrap();
        match related["relatedIdentifierType"].as_str().unwrap() {
            "DOI" => assert_eq!(qed_doi::parse_related_doi(id).ok().as_deref(), Some(id)),
            "URL" => assert!(id.starts_with("https://") && !id.contains(' '), "{id}"),
            other => panic!("unexpected identifier type {other}"),
        }
    }
}

#[test]
fn theorem_record_is_exactly_this() {
    let v = json_of(&theorem_record(), &theorem_entry());
    assert_schema_4(&v);
    let url = format!("https://github.com/leanprover-community/mathlib4/tree/{COMMIT}");
    assert_eq!(
        v,
        json!({
            "doi": DOI,
            "event": "publish",
            "url": "https://qedsquare.com/doi/10.82995/qed.2612.k7q2m",
            "schemaVersion": "http://datacite.org/schema/kernel-4",
            "creators": [{"name": "QED", "nameType": "Organizational"}],
            "titles": [{"title": "QED verification of Nat.exists_infinite_primes in Mathlib"}],
            "publisher": {"name": "QED"},
            "publicationYear": 2026,
            "types": {"resourceTypeGeneral": "Dataset", "resourceType": "Lean 4 verification record"},
            "dates": [{"date": "2026-12-01", "dateType": "Issued"}],
            "language": "en",
            "descriptions": [
                {
                    "description": format!("QED's record of its verification of the Lean 4 theorem Nat.exists_infinite_primes in Mathlib, at commit {COMMIT}. QED built the project in a sandbox, exported the compiled environment, replayed it in every kernel QED runs and checked the axioms. First verified on 1 Dec 2026. QED checked the Lean statement and nothing about its informal meaning."),
                    "descriptionType": "Abstract"
                },
                {
                    "description": "theorem Nat.exists_infinite_primes (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p",
                    "descriptionType": "TechnicalInfo"
                }
            ],
            "subjects": [{"subject": "mathematics/number-theory"}],
            "rightsList": [{
                "rights": "Creative Commons Zero v1.0 Universal",
                "rightsUri": "https://creativecommons.org/publicdomain/zero/1.0/legalcode",
                "rightsIdentifier": "CC0-1.0",
                "rightsIdentifierScheme": "SPDX",
                "schemeUri": "https://spdx.org/licenses/"
            }],
            "relatedIdentifiers": [
                {"relatedIdentifier": url, "relatedIdentifierType": "URL", "relationType": "IsDerivedFrom", "resourceTypeGeneral": "Software"},
                {"relatedIdentifier": "10.48550/arXiv.2308.07915", "relatedIdentifierType": "DOI", "relationType": "IsSupplementTo", "resourceTypeGeneral": "Preprint"},
                {"relatedIdentifier": "10.4007/annals.2014.179.3.7", "relatedIdentifierType": "DOI", "relationType": "IsSupplementTo"},
                {"relatedIdentifier": "https://leanprover-community.github.io/mathlib4_docs/", "relatedIdentifierType": "URL", "relationType": "References"},
                {"relatedIdentifier": "10.82995/qed.2612.p0j3c", "relatedIdentifierType": "DOI", "relationType": "IsPartOf", "resourceTypeGeneral": "Dataset"}
            ],
            "relatedItems": [{
                "relatedItemType": "Software",
                "relationType": "IsDerivedFrom",
                "relatedItemIdentifier": {"relatedItemIdentifier": url, "relatedItemIdentifierType": "URL"},
                "creators": [{"name": "Mathlib contributors", "nameType": "Organizational"}],
                "titles": [{"title": "Mathlib"}]
            }]
        })
    );
}

#[test]
fn qed_is_the_only_creator_and_authors_are_related() {
    let v = json_of(&theorem_record(), &theorem_entry());
    assert_eq!(strings(&v, &["creators", "name"]), ["QED"]);
    assert_eq!(
        strings(&v, &["relatedItems", "creators", "name"]),
        ["Mathlib contributors"]
    );
}

#[test]
fn a_formalization_by_qed_names_the_agent_and_model() {
    let mut record = theorem_record();
    record.formalized_by = Some(agent());
    let v = json_of(&record, &theorem_entry());
    assert_schema_4(&v);
    assert_eq!(
        strings(&v, &["creators", "name"]),
        ["QED", "qed-formalizer (claude-opus-5-5)"]
    );
    assert!(
        v["descriptions"][0]["description"]
            .as_str()
            .unwrap()
            .contains("QED's agent qed-formalizer wrote this formalization with the model claude-opus-5-5.")
    );
}

#[test]
fn a_project_version_is_versioned_by_its_commit() {
    let v = json_of(&project_record(), &project_entry());
    assert_schema_4(&v);
    assert_eq!(
        v["titles"][0]["title"],
        "QED verification of Mathlib at fc4f59e577fe"
    );
    assert_eq!(v["version"], COMMIT);
    assert_eq!(
        v["rightsList"][0]["rightsIdentifier"], "CC0-1.0",
        "every record, not only theorems"
    );
    assert!(v.get("subjects").is_none());
    assert_eq!(
        v["descriptions"].as_array().unwrap().len(),
        1,
        "no statement"
    );
}

#[test]
fn a_conditional_entry_names_its_axioms() {
    let mut record = theorem_record();
    record.status = EntryStatus::Conditional;
    record.extra_axioms = vec!["Lean.ofReduceBool".into()];
    let v = json_of(&record, &theorem_entry());
    assert!(
        v["descriptions"][0]["description"]
            .as_str()
            .unwrap()
            .contains(
                "The result depends on axioms beyond Lean's standard three: Lean.ofReduceBool."
            )
    );
    record.extra_axioms.clear();
    let err =
        datacite_attributes(DOI, "https://qedsquare.com", &theorem_entry(), &record).unwrap_err();
    assert_eq!(err.code(), "incomplete_record");
}

#[test]
fn nothing_unverified_gets_metadata() {
    for status in [
        EntryStatus::Failed,
        EntryStatus::Pending,
        EntryStatus::Incomplete,
    ] {
        let mut record = theorem_record();
        record.status = status;
        let err = datacite_attributes(DOI, "https://qedsquare.com", &theorem_entry(), &record)
            .unwrap_err();
        assert_eq!(err.code(), "not_verified", "{status:?}");
        assert!(!err.next_step().is_empty());
    }
}

#[test]
fn a_bad_paper_id_is_left_out_and_reported() {
    let mut record = theorem_record();
    record.papers.push(Paper::Arxiv("not-an-id".into()));
    let mapped =
        datacite_attributes(DOI, "https://qedsquare.com", &theorem_entry(), &record).unwrap();
    assert_eq!(mapped.skipped.len(), 1);
    assert_eq!(mapped.skipped[0].code(), "not_an_arxiv_id");
    assert_eq!(mapped.attributes.related_identifiers.len(), 5);
}

#[test]
fn incomplete_records_are_refused() {
    let entry = theorem_entry();
    type Change = Box<dyn Fn(&mut qed_doi::EntryRecord)>;
    let cases: Vec<(&str, Change)> = vec![
        ("statement", Box::new(|r| r.statement = None)),
        ("name", Box::new(|r| r.name = " ".into())),
        ("commit", Box::new(|r| r.work.commit = "main".into())),
        (
            "url",
            Box::new(|r| r.work.url_at_commit = "http://example.org".into()),
        ),
    ];
    for (what, change) in cases {
        let mut record = theorem_record();
        change(&mut record);
        let err = datacite_attributes(DOI, "https://qedsquare.com", &entry, &record).unwrap_err();
        assert_eq!(err.code(), "incomplete_record", "{what}");
    }
    let mut record = project_record();
    record.work.commit = "0".repeat(40);
    let err =
        datacite_attributes(DOI, "https://qedsquare.com", &project_entry(), &record).unwrap_err();
    assert_eq!(
        err.code(),
        "incomplete_record",
        "commit differs from the entry's"
    );
}

#[test]
fn the_landing_url_follows_the_origin() {
    let mapped = datacite_attributes(
        DOI,
        "http://127.0.0.1:8791/",
        &theorem_entry(),
        &theorem_record(),
    )
    .unwrap();
    assert_eq!(
        mapped.attributes.url,
        "http://127.0.0.1:8791/doi/10.82995/qed.2612.k7q2m"
    );
}
