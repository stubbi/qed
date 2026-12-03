# 0113: Citation formats, their types and how the page offers them

Status: proposed, 3 Dec 2026 (issue #13).

## Context

Researchers cite a verified theorem through a reference manager, which saves a page from its
metadata or imports BibTeX, RIS or CSL JSON. Agents that write bibliographies read the same. The
theorem page offered BibTeX and plain text only, had no address a reference manager could import
from, and carried no metadata a reference manager reads.

docs/distribution.md rules out `citation_*` tags on theorem pages: Scholar indexes scholarly
articles, and a theorem record is none. ADR 0002 now says the same. Issue #13 proposed Dublin Core,
which avoids the question.

What each format and each reader does was checked against its specification and, for Zotero, a
widely used reference manager whose import code is public, against that code (zotero/translators
at `b8ffbf0`, 25 Nov 2026):

- **BibTeX.** BibTeX counts every brace in a field, escaped or not, so `\{` alone unbalances an
  entry. biblatex reads `url` and `doi` verbatim. `@software` is biblatex's; BibTeX's standard
  styles warn about it and fall back to `@misc`.
- **RIS.** A line is two characters, two spaces, a hyphen and a space; `TY` comes first and `ER`
  last; lines end with CR LF. `COMP` is a computer program, whose `ET` is the version. An `AU`
  without a comma is a name in one part (Zotero imports it as an organisation). RIS has no escape
  for a line break.
- **CSL JSON.** The schema (citation-style-language/schema `csl-data.json`, v1.0.2) is an array of
  items, each with `id` and `type` and no field it does not define. `software` is a type since CSL
  1.0.2. Zotero's CSL JSON import does not list `software` among the types it detects, so it does
  not import such a file; its RIS and BibTeX imports work.
- **Dublin Core in HTML.** DCMI's DC-HTML declares the namespace with
  `<link rel="schema.DC" href="http://purl.org/dc/elements/1.1/">` and names elements `DC.title`
  and so on. Its `profile` attribute on `<head>` and the `scheme` attribute are obsolete in HTML5.
  Zotero reads `DC.*` through its RDF reader. With RDF present it defaults to a web page unless a
  type is certain, so `DC.type` `Software` saves a web page, and it splits a `DC.creator` without a
  comma into a given and a family name.
- **FAIR Signposting, level 1** (signposting.org/FAIR): the landing page's `Link` header has one
  `cite-as` that leads back to the page, `type` links (the schema.org type and `AboutPage`),
  `describedby` links with the media type of each metadata format (and `profile` for plain JSON),
  and at most one `license`, preferably an SPDX address without `.html`. A metadata resource names
  the page with `describes`.

## Decision

- **One source.** `crates/qed-web/src/cite.rs` builds every format from one `Citation`: authors,
  title, project, module or pair files, commit, the date of the run behind the status, the
  axioms a conditional theorem rests on, the run and its log entry, the page and the DOI. The page,
  its markdown copy, the files, `Accept`, the API's `cite` and MCP take it from there.
- **Authors.** `cite::authors` is the one place that names them. Today it is "{project}
  contributors", written as one name: braced in BibTeX, without a comma in RIS, `literal` in CSL
  JSON. Authors read from a project's own records (issue #21) change that one function.
- **Type.** The theorem is Lean source that a machine checked, as the JSON-LD says
  (`SoftwareSourceCode`, docs/seo.md). So RIS uses `COMP`, CSL JSON `software`, Dublin Core
  `Software` and Signposting `https://schema.org/SoftwareSourceCode`. BibTeX uses `@misc`, which
  BibTeX and biblatex both read without a warning. The commit is the version (`version`, `ET`).
  CSL JSON keeps `software` although Zotero does not import it yet: it is the schema's type for
  this, citeproc and pandoc read it, and the docs say to import RIS or BibTeX into a reference
  manager that refuses it.
- **Status in every format.** The BibTeX `note`, the RIS `N1`, the CSL `note`, `DC.description`
  and the plain text say "Verified by QED on {date}" ("Disproof verified" for a disproof), then
  "conditional on {axioms}" where it applies.
- **What to cite.** The DOI once QED registered one (ADR 0002), which resolves to the page; the page
  until then. That is `cite-as`, `DC.identifier`, the plain text's address and `cite.cite_as`.
- **Keys.** `qed:{project}:{name}`, with every character outside ASCII letters, digits, `.`, `_`
  and `-` written as `-`: such a key works in `\cite{}` under pdfLaTeX, in biber and in pandoc.
  Two names that differ only in such characters get the same key, which a reader renames.
- **Escaping.** BibTeX writes LaTeX's special characters escaped and braces as
  `\textbraceleft{}` and `\textbraceright{}`, so an entry's braces always balance. RIS and Dublin
  Core values are one line. CSL JSON puts the Lean name in `<span class="nocase">`, CSL's mark for
  text a style must not recase.
- **Addresses.** `{page}/cite.bib`, `cite.ris`, `cite.csl.json`, each with its media type,
  `X-Robots-Tag: noindex` and `Link: <page>; rel="describes"`. The page's address answers the same
  when `Accept` names a format exactly; a wildcard, an unknown type or no header keeps the HTML,
  and every answer there varies by `Accept`. A theorem QED does not list has no citation.
- **The page.** One tab per format in the Cite block, after the WAI-ARIA tabs pattern, built by the
  script from panels that without it show one after another under their headings. Each format has
  a copy button and a link that downloads its file. Dublin Core in the head (`DC.title`,
  `DC.creator`, `DC.date`, `DC.identifier`, `DC.type`, `DC.description`), no `citation_*` tag.
  FAIR Signposting level 1 in the `Link` header; the JSON record answers with `describes`.

## Alternatives

- **`citation_*` (Highwire) tags.** Zotero reads them best, but docs/distribution.md and ADR 0002
  rule them out. Whether QED should carry `citation_doi` once DOIs exist is the owner's question;
  this ADR does not change either rule.
- **CSL type `dataset` everywhere.** It would match the DOI's DataCite type (`Dataset`, "Lean 4
  verification record") and Zotero imports it, but it contradicts the page's JSON-LD and names the
  verification record, while every format names the theorem and its authors.
- **CSS-only tabs with radio buttons.** They work without the script, but a screen reader announces
  radio buttons, not tabs. Panels one after another without the script, as GOV.UK's tabs do, keep
  every format readable and give the tabs pattern where the script runs.
- **A redirect from the page address to the file for a citation `Accept`.** One more round trip,
  and clients that do not follow redirects get nothing. The page answers directly and names the
  file in `Content-Location`.

## Testing

- `biblatex` (typst, MIT or Apache-2.0, 20 releases since 2020, 5.8 million downloads, no RustSec
  advisory) is a dev-dependency only: the unit tests read every BibTeX entry back, hostile names
  included. It reads `\{` as an escaped brace where BibTeX does not, so a separate test counts the
  entry's braces.
- The one RIS parser found on crates.io, `biblib`, was first released in January 2025 and would add
  `compact_str` and `regex-lite`. RIS is a line format, so the tests check every line against the
  RIS line syntax and the tags of a `COMP` record instead.
- CSL JSON is checked against the official `csl-data.json`, vendored under
  `crates/qed-web/tests/fixtures/csl` with its MIT licence, with QED's own schema checker in strict
  mode.
- `crates/qed-web/tests/cite.rs` checks the page, the files, `Accept`, the headers and the API and
  MCP record; `check_site.py` checks the tabs in Chrome with the keyboard.

## Consequences

- A citation names the theorem's authors, and the DOI (ADR 0002) names QED's verification record,
  whose creator is QED. A reference manager that resolves the DOI gets DataCite's metadata, not the
  page's. The owner may want the two to agree before DOIs go live.
- When issue #21 reads authors from a project's records, persons get a family and a given name in
  every format; `Author` grows then, not before.
