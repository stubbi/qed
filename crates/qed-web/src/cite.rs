//! Citations of a listed theorem, in the formats reference managers read: BibTeX, RIS and CSL JSON,
//! plain text, and Dublin Core for the page's `<head>`. Each states the same facts: who, what, the
//! project and commit, the status and the date of the run behind it, any axiom the theorem is
//! conditional on, and where to find it. The theorem page shows them under "Cite" and serves them
//! at `{page}/cite.bib`, `cite.ris` and `cite.csl.json` and by `Accept` at its own address; the
//! API's `cite` carries them (docs/api.md, "Cite a theorem"). Every value is escaped for the syntax
//! it lands in. ADR 0113 records the choices.

use chrono::{DateTime, Datelike, Utc};
use qed_core::read::theorems::TheoremDetail;
use serde_json::{Value, json};

use crate::util;

/// A machine-readable citation format, at its own address and by `Accept`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bibtex,
    Ris,
    CslJson,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Bibtex, Format::Ris, Format::CslJson];

    /// The media type, as `Accept`, the `Link` header's `type` and `Content-Type` name it.
    pub fn media_type(self) -> &'static str {
        match self {
            Format::Bibtex => "application/x-bibtex",
            Format::Ris => "application/x-research-info-systems",
            Format::CslJson => "application/vnd.citationstyles.csl+json",
        }
    }

    /// `Content-Type`: the media type, with the character set where the type does not fix it.
    pub fn content_type(self) -> &'static str {
        match self {
            Format::Bibtex => "application/x-bibtex; charset=utf-8",
            Format::Ris => "application/x-research-info-systems; charset=utf-8",
            Format::CslJson => "application/vnd.citationstyles.csl+json",
        }
    }

    /// The last segment of the format's address under the theorem page.
    pub fn file(self) -> &'static str {
        match self {
            Format::Bibtex => "cite.bib",
            Format::Ris => "cite.ris",
            Format::CslJson => "cite.csl.json",
        }
    }

    /// The extension of a saved file.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Bibtex => "bib",
            Format::Ris => "ris",
            Format::CslJson => "json",
        }
    }

    /// What the page calls the format.
    pub fn label(self) -> &'static str {
        match self {
            Format::Bibtex => "BibTeX",
            Format::Ris => "RIS",
            Format::CslJson => "CSL JSON",
        }
    }

    pub fn of_file(file: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.file() == file)
    }

    pub fn of_media_type(media_type: &str) -> Option<Format> {
        Format::ALL
            .into_iter()
            .find(|f| f.media_type().eq_ignore_ascii_case(media_type))
    }
}

/// A name a citation gives as an author, always as one unit: never split into given and family
/// names, so that "Mathlib contributors" stays an organisation in every format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
}

/// Whom a citation names as the theorem's authors. QED records no person behind a project, so the
/// one author is the project's contributors. This is the one place that decides it: every format,
/// the page and the API take the authors from here.
pub fn authors(t: &TheoremDetail) -> Vec<Author> {
    vec![Author {
        name: format!("{} contributors", t.project_name),
    }]
}

/// What every format of a listed theorem's citation states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citation {
    /// The BibTeX key and the CSL `id`: ASCII, safe in `\cite{}` and in a file name ([`key`]).
    pub key: String,
    /// The Lean name.
    pub name: String,
    /// A disproof: the record verifies the negation of `name`'s statement.
    pub disproof: bool,
    pub authors: Vec<Author>,
    pub project: String,
    /// `module Mathlib.Data.Nat.Prime.Infinite`, `challenge and solution files` or `project`.
    pub location: String,
    pub commit: Option<String>,
    /// When the run behind the status finished.
    pub verified: Option<DateTime<Utc>>,
    /// The axioms beyond the standard three, when the status is `conditional`.
    pub conditional_on: Vec<String>,
    pub verification: Option<String>,
    pub log_seq: Option<i64>,
    /// The theorem page, on the canonical origin.
    pub url: String,
    pub doi: Option<String>,
}

impl Citation {
    /// The citation of a listed theorem, whose page is at `url`. The caller decides that it is
    /// listed and reads the DOI.
    pub fn of(t: &TheoremDetail, url: String, doi: Option<String>) -> Citation {
        let pair = t.candidate_kind.as_deref() == Some("pair");
        let location = match (&t.module, pair) {
            (_, true) => "challenge and solution files".to_string(),
            (Some(m), false) => format!("module {m}"),
            (None, false) => "project".to_string(),
        };
        let conditional_on = if t.status == "conditional" {
            t.axioms
                .iter()
                .flatten()
                .filter(|a| !qed_core::read::is_standard_axiom(a))
                .cloned()
                .collect()
        } else {
            vec![]
        };
        Citation {
            key: key(&t.project_slug, &t.name),
            name: t.name.clone(),
            disproof: qed_core::read::is_disproof(t.polarity.as_deref()),
            authors: authors(t),
            project: t.project_name.clone(),
            location,
            commit: t.commit(),
            verified: t.last_verified_at,
            conditional_on,
            verification: t.verification_id.map(|v| v.to_string()),
            log_seq: t.log_seq,
            url,
            doi,
        }
    }

    /// The title: the Lean name, or "Disproof of" it.
    pub fn title(&self) -> String {
        crate::render::record_title(&self.name, self.disproof.then_some("disproof"))
    }

    /// The address to cite: the DOI when QED registered one, which resolves to the page, else the
    /// page itself.
    pub fn cite_as(&self) -> String {
        match &self.doi {
            Some(d) => format!("https://doi.org/{d}"),
            None => self.url.clone(),
        }
    }

    /// The status and the date of the run, with `day` writing the date: "Verified by QED on
    /// 2026-12-01, conditional on Lean.ofReduceBool".
    pub fn status(&self, day: fn(&DateTime<Utc>) -> String) -> String {
        let mut s = format!(
            "{} by QED on {}",
            if self.disproof {
                "Disproof verified"
            } else {
                "Verified"
            },
            self.verified
                .as_ref()
                .map(day)
                .unwrap_or_else(|| "a date QED did not record".into())
        );
        if !self.conditional_on.is_empty() {
            s.push_str(", conditional on ");
            s.push_str(&self.conditional_on.join(", "));
        }
        s
    }

    /// The first 12 characters of the commit.
    fn commit_short(&self) -> Option<String> {
        self.commit.as_deref().map(|c| util::short(c, 12))
    }

    /// "Lean 4 theorem in Mathlib, module M, commit fc4f59e577fe".
    fn published(&self) -> String {
        let mut s = format!("Lean 4 theorem in {}, {}", self.project, self.location);
        if let Some(c) = self.commit_short() {
            s.push_str(&format!(", commit {c}"));
        }
        s
    }

    /// "verification <id>, log entry 12", or empty: the run behind the status, and its place in
    /// the log.
    fn evidence(&self) -> String {
        let mut parts = vec![];
        if let Some(v) = &self.verification {
            parts.push(format!("verification {v}"));
        }
        if let Some(s) = self.log_seq {
            parts.push(format!("log entry {s}"));
        }
        parts.join(", ")
    }

    /// The note RIS, CSL JSON and Dublin Core carry: status, date, where, the run, and what QED
    /// checked.
    pub fn note(&self) -> String {
        let mut s = format!("{}. {}.", self.status(util::iso_day), self.published());
        let evidence = self.evidence();
        if !evidence.is_empty() {
            s.push_str(&format!(" QED {evidence}."));
        }
        s.push_str(" QED checked the Lean statement only.");
        s
    }

    /// A BibTeX `@misc` entry, which BibTeX and biblatex both read.
    pub fn bibtex(&self) -> String {
        let authors: Vec<String> = self
            .authors
            .iter()
            .map(|a| format!("{{{}}}", bibtex_text(&a.name)))
            .collect();
        let mut note = self.status(util::iso_day);
        let evidence = self.evidence();
        if !evidence.is_empty() {
            note.push_str(&format!(", {evidence}"));
        }
        note.push_str(". QED checked the Lean statement only.");
        let mut fields: Vec<(&str, String)> = vec![
            ("title", format!("{{{}}}", bibtex_text(&self.title()))),
            ("author", authors.join(" and ")),
            ("howpublished", bibtex_text(&self.published())),
        ];
        if let Some(c) = &self.commit {
            fields.push(("version", bibtex_text(c)));
        }
        fields.push(("note", bibtex_text(&note)));
        if let Some(d) = &self.verified {
            fields.push(("year", d.year().to_string()));
        }
        // DOIs and URLs are verbatim fields in biblatex; QED writes both, so neither holds a brace.
        if let Some(d) = &self.doi {
            fields.push(("doi", bibtex_verbatim(d)));
        }
        fields.push(("url", bibtex_verbatim(&self.url)));
        let body: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("  {k:<12} = {{{v}}}"))
            .collect();
        format!("@misc{{{},\n{}\n}}\n", self.key, body.join(",\n"))
    }

    /// A RIS record of type `COMP` (computer program), lines ended with CR LF as the format asks.
    pub fn ris(&self) -> String {
        let mut lines: Vec<(&str, String)> = vec![("TY", "COMP".into()), ("TI", self.title())];
        for a in &self.authors {
            lines.push(("AU", a.name.clone()));
        }
        if let Some(d) = &self.verified {
            lines.push(("PY", format!("{:04}", d.year())));
            lines.push(("DA", d.format("%Y/%m/%d/").to_string()));
        }
        if let Some(c) = &self.commit {
            lines.push(("ET", c.clone()));
        }
        lines.push(("LA", "Lean 4".into()));
        lines.push(("DP", "QED".into()));
        lines.push(("UR", self.url.clone()));
        if let Some(d) = &self.doi {
            lines.push(("DO", d.clone()));
        }
        lines.push(("N1", self.note()));
        let mut out = String::new();
        for (tag, value) in lines {
            out.push_str(&format!("{tag}  - {}\r\n", ris_text(&value)));
        }
        out.push_str("ER  - \r\n");
        out
    }

    /// A CSL JSON item of type `software`. CSL JSON is an array of items; [`Citation::csl_json`]
    /// writes the one-item array.
    pub fn csl(&self) -> Value {
        let mut item = json!({
            "id": self.key,
            "citation-key": self.key,
            "type": "software",
            "title": csl_title(&self.title(), &self.name),
            "author": self.authors.iter().map(|a| json!({"literal": a.name})).collect::<Vec<_>>(),
            "genre": "Lean 4 theorem",
            "source": "QED",
            "URL": self.url,
            "note": self.note(),
        });
        if let Some(o) = item.as_object_mut() {
            if let Some(d) = &self.verified {
                o.insert(
                    "issued".into(),
                    json!({"date-parts": [[d.year(), d.month(), d.day()]]}),
                );
            }
            if let Some(c) = &self.commit {
                o.insert("version".into(), json!(c));
            }
            if let Some(d) = &self.doi {
                o.insert("DOI".into(), json!(d));
            }
        }
        item
    }

    /// The CSL JSON document: an array with the one item, as reference managers and citeproc read
    /// it.
    pub fn csl_json(&self) -> String {
        let doc = Value::Array(vec![self.csl()]);
        let mut s = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        s.push('\n');
        s
    }

    /// The plain-text citation: authors, title, where, status, address.
    pub fn text(&self) -> String {
        let authors: Vec<&str> = self.authors.iter().map(|a| a.name.as_str()).collect();
        let mut place = format!("Lean 4 theorem in {} ({}", self.project, self.location);
        if let Some(c) = self.commit_short() {
            place.push_str(&format!(", commit {c}"));
        }
        place.push(')');
        format!(
            "{}. {}. {place}. {}. {}",
            authors.join(", "),
            self.title(),
            self.status(util::day),
            self.cite_as()
        )
    }

    /// The citation in `format`.
    pub fn render(&self, format: Format) -> String {
        match format {
            Format::Bibtex => self.bibtex(),
            Format::Ris => self.ris(),
            Format::CslJson => self.csl_json(),
        }
    }

    /// The name a saved file takes: `qed-mathlib-Nat.exists_infinite_primes.bib`.
    pub fn file_name(&self, format: Format) -> String {
        format!("{}.{}", self.key.replace(':', "-"), format.extension())
    }

    /// Dublin Core elements for the page's `<head>`, as `DC.<element>` names and values, in the
    /// form docs/seo.md describes: title, one creator per author, the date of the run, the address
    /// to cite, the DCMI type and the note.
    pub fn dublin_core(&self) -> Vec<(&'static str, String)> {
        let mut out = vec![("DC.title", self.title())];
        for a in &self.authors {
            out.push(("DC.creator", a.name.clone()));
        }
        if let Some(d) = &self.verified {
            out.push(("DC.date", util::iso_day(d)));
        }
        out.push(("DC.identifier", self.cite_as()));
        out.push(("DC.type", "Software".into()));
        out.push(("DC.description", self.note()));
        out
    }
}

impl Citation {
    /// The page's `Link` header in the FAIR Signposting profile, level 1 (signposting.org/FAIR):
    /// `cite-as` the address to cite, which leads to the page; `type` the schema.org type the
    /// page's JSON-LD gives and `AboutPage`; `describedby` each citation format and the JSON
    /// record (`record`, in the format the OpenAPI schema `profile` names); and `license` the
    /// project's licence as an SPDX address, when it is an SPDX identifier.
    pub fn signposting(&self, record: &str, profile: &str, licence: Option<&str>) -> String {
        let mut links = vec![
            format!("<{}>; rel=\"cite-as\"", self.cite_as()),
            "<https://schema.org/SoftwareSourceCode>; rel=\"type\"".to_string(),
            "<https://schema.org/AboutPage>; rel=\"type\"".to_string(),
        ];
        for f in Format::ALL {
            links.push(format!(
                "<{}/{}>; rel=\"describedby\"; type=\"{}\"",
                self.url,
                f.file(),
                f.media_type()
            ));
        }
        links.push(format!(
            "<{record}>; rel=\"describedby\"; type=\"application/json\"; profile=\"{profile}\""
        ));
        if let Some(l) = licence.filter(|l| spdx_id(l)) {
            links.push(format!("<https://spdx.org/licenses/{l}>; rel=\"license\""));
        }
        links.join(", ")
    }
}

/// Whether `s` is one SPDX licence identifier, such as `Apache-2.0`, which has an address at
/// spdx.org; an expression such as `MIT OR Apache-2.0`, or a `LicenseRef-` of the project's own,
/// has none.
fn spdx_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with("LicenseRef-")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

/// A citation key: `qed:{project}:{name}`, with every character outside ASCII letters, digits,
/// `.`, `_` and `-` written as `-`. Such a key works in `\cite{}` under every TeX engine, in biber
/// and in pandoc, and as a file name.
pub fn key(project: &str, name: &str) -> String {
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    format!("qed:{}:{}", safe(project), safe(name))
}

/// Text for a braced BibTeX field, as LaTeX prints it. The characters LaTeX gives a meaning are
/// escaped. Braces become `\textbraceleft{}` and `\textbraceright{}`: BibTeX counts every brace,
/// escaped or not, so `\{` alone would unbalance the entry. Line breaks and other control
/// characters become spaces.
pub fn bibtex_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '#' | '$' | '%' | '&' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '{' => out.push_str("\\textbraceleft{}"),
            '}' => out.push_str("\\textbraceright{}"),
            '^' => out.push_str("\\textasciicircum{}"),
            '~' => out.push_str("\\textasciitilde{}"),
            '\\' => out.push_str("\\textbackslash{}"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// A value for a verbatim BibTeX field (`doi`, `url`): as it is, without braces or control
/// characters, which no address QED writes holds.
fn bibtex_verbatim(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '{' | '}') && !c.is_control())
        .collect()
}

/// A RIS value: one line, so line breaks and other control characters become spaces.
fn ris_text(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// A CSL title with the Lean name in `<span class="nocase">`, CSL's mark for text a style must not
/// change the case of: a Lean name is case-sensitive.
fn csl_title(title: &str, name: &str) -> String {
    match title.strip_suffix(name) {
        Some(lead) => format!("{lead}<span class=\"nocase\">{name}</span>"),
        None => title.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn citation() -> Citation {
        Citation {
            key: key("mathlib", "Nat.exists_infinite_primes"),
            name: "Nat.exists_infinite_primes".into(),
            disproof: false,
            authors: vec![Author {
                name: "Mathlib contributors".into(),
            }],
            project: "Mathlib".into(),
            location: "module Mathlib.Data.Nat.Prime.Infinite".into(),
            commit: Some("fc4f59e577feb1a4956671bc04ac18aaaf8cd842".into()),
            verified: Some(
                DateTime::parse_from_rfc3339("2026-12-01T22:40:00Z")
                    .expect("date")
                    .with_timezone(&Utc),
            ),
            conditional_on: vec![],
            verification: Some("52817ea8-2f97-4fb7-a263-4d0211ee0a0a".into()),
            log_seq: Some(12),
            url: "https://qed.so/t/mathlib/Nat.exists_infinite_primes".into(),
            doi: None,
        }
    }

    #[test]
    fn the_formats_of_a_verified_theorem() {
        let c = citation();
        assert_eq!(
            c.bibtex(),
            "@misc{qed:mathlib:Nat.exists_infinite_primes,\n  title        = {{Nat.exists\\_infinite\\_primes}},\n  author       = {{Mathlib contributors}},\n  howpublished = {Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe},\n  version      = {fc4f59e577feb1a4956671bc04ac18aaaf8cd842},\n  note         = {Verified by QED on 2026-12-01, verification 52817ea8-2f97-4fb7-a263-4d0211ee0a0a, log entry 12. QED checked the Lean statement only.},\n  year         = {2026},\n  url          = {https://qed.so/t/mathlib/Nat.exists_infinite_primes}\n}\n"
        );
        assert_eq!(
            c.ris(),
            "TY  - COMP\r\nTI  - Nat.exists_infinite_primes\r\nAU  - Mathlib contributors\r\nPY  - 2026\r\nDA  - 2026/12/01/\r\nET  - fc4f59e577feb1a4956671bc04ac18aaaf8cd842\r\nLA  - Lean 4\r\nDP  - QED\r\nUR  - https://qed.so/t/mathlib/Nat.exists_infinite_primes\r\nN1  - Verified by QED on 2026-12-01. Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe. QED verification 52817ea8-2f97-4fb7-a263-4d0211ee0a0a, log entry 12. QED checked the Lean statement only.\r\nER  - \r\n"
        );
        assert_eq!(
            c.csl(),
            json!({
                "id": "qed:mathlib:Nat.exists_infinite_primes",
                "citation-key": "qed:mathlib:Nat.exists_infinite_primes",
                "type": "software",
                "title": "<span class=\"nocase\">Nat.exists_infinite_primes</span>",
                "author": [{"literal": "Mathlib contributors"}],
                "genre": "Lean 4 theorem",
                "source": "QED",
                "issued": {"date-parts": [[2026, 12, 1]]},
                "version": "fc4f59e577feb1a4956671bc04ac18aaaf8cd842",
                "URL": "https://qed.so/t/mathlib/Nat.exists_infinite_primes",
                "note": "Verified by QED on 2026-12-01. Lean 4 theorem in Mathlib, module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe. QED verification 52817ea8-2f97-4fb7-a263-4d0211ee0a0a, log entry 12. QED checked the Lean statement only."
            })
        );
        assert_eq!(
            c.text(),
            "Mathlib contributors. Nat.exists_infinite_primes. Lean 4 theorem in Mathlib (module Mathlib.Data.Nat.Prime.Infinite, commit fc4f59e577fe). Verified by QED on 1 Dec 2026. https://qed.so/t/mathlib/Nat.exists_infinite_primes"
        );
        assert_eq!(
            c.file_name(Format::Ris),
            "qed-mathlib-Nat.exists_infinite_primes.ris"
        );
    }

    /// Conditional on an axiom, a disproof and a DOI: each format says so.
    #[test]
    fn status_axioms_and_doi_reach_every_format() {
        let mut c = citation();
        c.conditional_on = vec!["Lean.ofReduceBool".into()];
        c.disproof = true;
        c.doi = Some("10.82995/qed.2612.abcde".into());
        let status = "Disproof verified by QED on 2026-12-01, conditional on Lean.ofReduceBool";
        assert!(c.bibtex().contains(status), "{}", c.bibtex());
        assert!(
            c.bibtex()
                .contains("  doi          = {10.82995/qed.2612.abcde},\n")
        );
        assert!(
            c.bibtex()
                .contains("title        = {{Disproof of Nat.exists\\_infinite\\_primes}}")
        );
        assert!(c.ris().contains(&format!("N1  - {status}. ")));
        assert!(c.ris().contains("DO  - 10.82995/qed.2612.abcde\r\n"));
        assert!(
            c.ris()
                .contains("TI  - Disproof of Nat.exists_infinite_primes\r\n")
        );
        let csl = c.csl();
        assert!(csl["note"].as_str().unwrap().starts_with(status));
        assert_eq!(csl["DOI"], "10.82995/qed.2612.abcde");
        assert_eq!(
            csl["title"],
            "Disproof of <span class=\"nocase\">Nat.exists_infinite_primes</span>"
        );
        assert!(
            c.text()
                .contains("Disproof verified by QED on 1 Dec 2026, conditional on Lean.ofReduceBool. https://doi.org/10.82995/qed.2612.abcde"),
            "{}",
            c.text()
        );
        let dc = c.dublin_core();
        assert!(dc.contains(&(
            "DC.identifier",
            "https://doi.org/10.82995/qed.2612.abcde".into()
        )));
        assert!(
            dc.iter()
                .any(|(k, v)| *k == "DC.description" && v.starts_with(status))
        );
    }

    #[test]
    fn keys_are_ascii_and_safe_in_cite() {
        assert_eq!(key("mathlib", "Nat.succ_le'"), "qed:mathlib:Nat.succ_le-");
        assert_eq!(key("mathlib", "Real.π_pos"), "qed:mathlib:Real.-_pos");
        assert_eq!(
            key("qed-dev-examples", "«a b%c}\\d#»"),
            "qed:qed-dev-examples:-a-b-c--d--"
        );
    }

    #[test]
    fn bibtex_text_keeps_braces_balanced() {
        assert_eq!(bibtex_text("Nat.two_le 50%"), "Nat.two\\_le 50\\%");
        let hostile = "a{b}}c\\d^e~f#g$h&i\nj";
        let t = bibtex_text(hostile);
        assert_eq!(t.matches('{').count(), t.matches('}').count(), "{t}");
        assert!(!t.contains('\n'));
        assert_eq!(
            t,
            "a\\textbraceleft{}b\\textbraceright{}\\textbraceright{}c\\textbackslash{}d\\textasciicircum{}e\\textasciitilde{}f\\#g\\$h\\&i j"
        );
    }

    /// biblatex's own parser (the `biblatex` crate) reads every entry back: one `@misc` entry with
    /// QED's key, the title as written, one author kept whole, and the verbatim fields as they are.
    #[test]
    fn bibtex_reads_back_with_a_bibtex_parser() {
        use biblatex::{Bibliography, ChunksExt, EntryType};
        for (name, project) in [
            ("Nat.exists_infinite_primes", "Mathlib"),
            ("Nat.succ_le'", "Mathlib"),
            ("Real.π_pos", "Mathlib"),
            ("«a{b}}c\\d^e~f#g$h&i%j»", "Odd {project} and co, Ltd."),
            ("«x\ny» and «or»", "A and B"),
        ] {
            let mut c = citation();
            c.name = name.into();
            c.key = key("p", name);
            c.authors = vec![Author {
                name: format!("{project} contributors"),
            }];
            c.project = project.into();
            c.doi = Some("10.82995/qed.2612.abcde".into());
            c.conditional_on = vec!["Lean.ofReduceBool".into()];
            let entry = c.bibtex();
            // BibTeX counts every brace, escaped or not, so the entry's braces balance as written.
            // The parser below is laxer: it reads `\{` as a brace that does not count.
            assert_eq!(
                entry.matches('{').count(),
                entry.matches('}').count(),
                "{entry}"
            );
            let bib =
                Bibliography::parse(&entry).unwrap_or_else(|e| panic!("{name:?}: {e:?}\n{entry}"));
            assert_eq!(bib.len(), 1, "{name:?}");
            let e = bib.get(&c.key).expect("the entry by its key");
            assert_eq!(e.entry_type, EntryType::Misc);
            let title = e.title().expect("title").format_verbatim();
            assert_eq!(title, c.title().replace('\n', " "), "{name:?}");
            let authors = e.author().expect("author");
            assert_eq!(authors.len(), 1, "{name:?}: {authors:?}");
            assert_eq!(authors[0].name, format!("{project} contributors"));
            assert_eq!(authors[0].given_name, "");
            assert_eq!(e.doi().expect("doi"), "10.82995/qed.2612.abcde");
            assert_eq!(e.url().expect("url"), c.url);
            assert_eq!(
                e.version().expect("version").format_verbatim(),
                c.commit.clone().unwrap_or_default()
            );
            let note = e.note().expect("note").format_verbatim();
            assert!(
                note.starts_with("Verified by QED on 2026-12-01, conditional on Lean.ofReduceBool"),
                "{note}"
            );
            assert!(
                e.how_published()
                    .expect("howpublished")
                    .format_verbatim()
                    .starts_with(&format!("Lean 4 theorem in {project}, "))
            );
        }
    }

    /// Hostile values for every format: braces, a backslash, LaTeX's special characters, a line
    /// break, a comma and HTML-like text.
    fn hostile() -> Citation {
        let mut c = citation();
        c.name = "«a{b}}c\\d^e~f#g$h&i%j\r\nk <i>l</i>»".into();
        c.key = key("p", &c.name);
        c.project = "Odd, {project}\nand co".into();
        c.authors = vec![Author {
            name: format!("{} contributors", c.project),
        }];
        c.conditional_on = vec!["Lean.ofReduceBool".into(), "Foo.ax".into()];
        c.doi = Some("10.82995/qed.2612.abcde".into());
        c
    }

    /// Every RIS line is a tag, two spaces, a hyphen and a space, then one line of value, ended by
    /// CR LF; `TY` comes first and `ER` last. The tags are those of a COMP record in the RIS
    /// specification.
    #[test]
    fn ris_is_one_record_of_tagged_lines() {
        for c in [citation(), hostile()] {
            let ris = c.ris();
            assert!(ris.ends_with("ER  - \r\n"), "{ris:?}");
            let body = ris.strip_suffix("\r\n").expect("ends with CR LF");
            let lines: Vec<&str> = body.split("\r\n").collect();
            assert_eq!(lines.first(), Some(&"TY  - COMP"));
            assert_eq!(lines.last(), Some(&"ER  - "));
            for line in &lines {
                let (tag, value) = line.split_at(6);
                assert!(
                    tag.len() == 6
                        && tag[..2]
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                        && &tag[2..] == "  - ",
                    "{line:?}"
                );
                assert!(!value.contains(['\r', '\n']), "{line:?}");
                assert!(
                    [
                        "TY", "TI", "AU", "PY", "DA", "ET", "LA", "DP", "UR", "DO", "N1", "ER"
                    ]
                    .contains(&&tag[..2]),
                    "{line:?}"
                );
            }
            assert_eq!(lines.iter().filter(|l| l.starts_with("TY")).count(), 1);
            assert!(lines.contains(&"DA  - 2026/12/01/") && lines.contains(&"PY  - 2026"));
        }
        let ris = hostile().ris();
        assert!(
            ris.contains("TI  - «a{b}}c\\d^e~f#g$h&i%j  k <i>l</i>»\r\n"),
            "{ris}"
        );
        assert!(ris.contains(
            "N1  - Verified by QED on 2026-12-01, conditional on Lean.ofReduceBool, Foo.ax. "
        ));
    }

    /// The CSL JSON document fits the Citation Style Language's own input schema (csl-data.json,
    /// v1.0.2, vendored under tests/fixtures/csl with its MIT licence), which allows no field it
    /// does not define.
    #[test]
    fn csl_json_fits_the_csl_schema() {
        use crate::schema_check::{Mode, check};
        let schema: Value =
            serde_json::from_str(include_str!("../tests/fixtures/csl/csl-data.json"))
                .expect("the CSL schema");
        for c in [citation(), hostile()] {
            let doc: Value = serde_json::from_str(&c.csl_json()).expect("CSL JSON");
            let wrong = check(&doc, &schema, &schema, Mode::Strict);
            assert!(wrong.is_empty(), "{wrong:?}\n{doc}");
            assert_eq!(doc[0]["id"], c.key);
        }
        // The checker reads this schema: a field CSL does not define, and a type it does not list,
        // are found.
        let mut doc = Value::Array(vec![citation().csl()]);
        doc[0]["howpublished"] = json!("x");
        doc[0]["type"] = json!("theorem");
        assert_eq!(check(&doc, &schema, &schema, Mode::Strict).len(), 2);
    }

    #[test]
    fn signposting_links_the_page_s_metadata() {
        let c = citation();
        let links = c.signposting(
            "https://qed.so/api/v1/theorems/mathlib/Nat.exists_infinite_primes",
            "https://qed.so/api/openapi.json#/components/schemas/TheoremRecord",
            Some("Apache-2.0"),
        );
        assert_eq!(
            links,
            "<https://qed.so/t/mathlib/Nat.exists_infinite_primes>; rel=\"cite-as\", <https://schema.org/SoftwareSourceCode>; rel=\"type\", <https://schema.org/AboutPage>; rel=\"type\", <https://qed.so/t/mathlib/Nat.exists_infinite_primes/cite.bib>; rel=\"describedby\"; type=\"application/x-bibtex\", <https://qed.so/t/mathlib/Nat.exists_infinite_primes/cite.ris>; rel=\"describedby\"; type=\"application/x-research-info-systems\", <https://qed.so/t/mathlib/Nat.exists_infinite_primes/cite.csl.json>; rel=\"describedby\"; type=\"application/vnd.citationstyles.csl+json\", <https://qed.so/api/v1/theorems/mathlib/Nat.exists_infinite_primes>; rel=\"describedby\"; type=\"application/json\"; profile=\"https://qed.so/api/openapi.json#/components/schemas/TheoremRecord\", <https://spdx.org/licenses/Apache-2.0>; rel=\"license\""
        );
        let mut with_doi = citation();
        with_doi.doi = Some("10.82995/qed.2612.abcde".into());
        assert!(
            with_doi
                .signposting("r", "p", None)
                .starts_with("<https://doi.org/10.82995/qed.2612.abcde>; rel=\"cite-as\", ")
        );
        for l in ["MIT OR Apache-2.0", "LicenseRef-mine", "", "a>b"] {
            assert!(!c.signposting("r", "p", Some(l)).contains("license"), "{l}");
        }
    }

    #[test]
    fn formats_by_file_and_media_type() {
        for f in Format::ALL {
            assert_eq!(Format::of_file(f.file()), Some(f));
            assert_eq!(Format::of_media_type(f.media_type()), Some(f));
            assert!(f.content_type().starts_with(f.media_type()));
        }
        assert_eq!(
            Format::of_media_type("APPLICATION/X-BIBTEX"),
            Some(Format::Bibtex)
        );
        assert_eq!(Format::of_file("cite.txt"), None);
    }
}
