# 0113: Citation formats, their types and how the page offers them

Status: proposed, 3 Dec 2026 (issue #13; revised after review round 1).

## Context

Researchers cite a verified theorem through a reference manager, which saves a page from its
metadata or imports BibTeX, RIS or CSL JSON. Agents that write bibliographies read the same. The
theorem page offered BibTeX and plain text only, had no address a reference manager could import
from, and carried no metadata a reference manager reads.

docs/distribution.md rules out `citation_*` tags on theorem pages: Scholar indexes scholarly
articles, and a theorem record is none. ADR 0002 now says the same. Issue #13 proposed Dublin Core,
which avoids the question.

What each format and each reader does was checked against its specification, against pandoc 3.1.3
with its citeproc and BibTeX 0.99d with `plain.bst` run here, and against the import code of Zotero,
a widely used reference manager whose code is public (zotero/translators, zotero/utilities and
zotero-schema, master of 3 Dec 2026):

- **What a citation shows.** Styles print the title, the authors, the date, the address, and some
  of genre, publisher and medium. They do not print notes. pandoc prints CSL `genre`, `publisher`
  and `medium`, BibTeX `howpublished` and RIS `PB`, and neither `note` nor `version`. `plain.bst`
  prints `howpublished` and `note`. Zotero imports BibTeX `note` and RIS `N1` as child notes, which
  no bibliography shows, and BibTeX `howpublished` into its Extra field; it prints RIS `PB` (a
  program's company, CSL `publisher`) and CSL `genre` (a dataset's type).
- **Names.** A group's name must stay one name. Zotero keeps a braced BibTeX name, a RIS `AU`
  without a given name and a CSL `literal` whole. pandoc's RIS reader splits an `AU` without a
  comma at its last space and keeps one that ends with a comma; the RIS specification reads that as
  a family name with no given name, and so does Zotero. Zotero's page saver splits a `DC.creator`
  without a comma at its last space, so "Mathlib contributors" becomes the person "contributors,
  Mathlib".
- **Types.** Zotero's CSL JSON import refuses an item of type `software`: the list of types it
  detects has no `software`. It accepts `dataset` and keeps `genre`, `version` and `DOI` there.
  With RDF data on a page it saves a web page unless the type is certain; `DC.type` `Dataset` is
  certain (a Dataset item), `Software` is a guess (a web page).
- **Keys.** BibTeX compares keys without regard to case: two entries `Foo.bar` and `Foo.Bar` are a
  "Repeated entry". pandoc reads a key without braces only if every punctuation character in it is
  followed by a letter, a digit or `_`; a key that ends in `-` or holds `.-` is cut short, and the
  citation can then point at another entry without a warning.
- **BibTeX.** It counts every brace in a field, escaped or not, so `\{` alone unbalances an entry.
  biblatex reads `url` and `doi` verbatim. `@software` is biblatex's; BibTeX's standard styles warn
  about it and fall back to `@misc`.
- **RIS.** A line is two characters, two spaces, a hyphen and a space; `TY` comes first and `ER`
  last; lines end with CR LF. RIS has no escape for a line break.
- **CSL JSON.** The schema (citation-style-language/schema `csl-data.json`, v1.0.2) is an array of
  items, each with `id` and `type` and no field it does not define. Processors read `<i>`, `<span>`
  and the like in a string as markup; pandoc prints `&lt;` as it is, so there is no literal `<`.
- **Dublin Core in HTML.** DCMI's DC-HTML declares the namespace with
  `<link rel="schema.DC" href="http://purl.org/dc/elements/1.1/">` and names elements `DC.title`
  and so on. Its `profile` attribute on `<head>` and the `scheme` attribute are obsolete in HTML5.
- **FAIR Signposting, level 1** (signposting.org/FAIR): the landing page's `Link` header has one
  `cite-as` that leads back to the page, `type` links (the schema.org type and `AboutPage`),
  `describedby` links with the media type of each metadata format (and `profile` for plain JSON),
  and at most one `license`, preferably an SPDX address without `.html`. A metadata resource names
  the page with `describes`.

## Decision

- **One source.** `crates/qed-web/src/cite.rs` builds every format from one `Citation`: authors,
  title, project and module or pair files, commit, the date of the run behind the status, the
  axioms a conditional theorem rests on, the run and its log entry, the page and the DOI. The page,
  its markdown copy, the files, `Accept`, the API's `cite` and MCP take it from there.
- **What is printed.** The title is the Lean name, "Disproof of" it for a disproof, and for a
  conditional theorem ", conditional on" each axiom beyond the standard three: every style prints
  a title, so the condition reaches every citation. The verdict and the date of the run go in the
  field each format's readers print: BibTeX `howpublished` and RIS `PB` ("Lean 4 theorem in
  Mathlib, module M, commit C. Verified by QED on 2026-12-01") and CSL `genre` ("Lean 4 theorem,
  verified by QED on 2026-12-01"). BibTeX `note`, RIS `N1`, CSL `note` and `DC.description` keep
  all of it with the run and its log entry.
- **Authors.** `cite::authors` is the one place that names them. Today it is "{project}
  contributors", written as one name in every format: braced in BibTeX, ended by a comma in RIS,
  `literal` in CSL JSON. Dublin Core has no `DC.creator`: no form of a group's name there survives
  Zotero, and no author is better than a made-up person. When issue #21 reads authors from a
  project's records, persons get a family and a given name in every format, `DC.creator` as
  "Family, Given" included; `Author` grows then, not before.
- **Types.** The JSON-LD and the Signposting `type` keep `SoftwareSourceCode`, for the theorem as
  source code. Each citation format takes the type its readers handle best: BibTeX `@misc`, which
  BibTeX and biblatex both read without a warning; RIS `COMP`, which Zotero imports as a program
  that keeps `PB` and `ET` (the version, the commit); CSL `dataset`, the one type Zotero accepts
  that keeps `genre`, `version` and `DOI`, and the type of QED's DOI record (ADR 0002); and
  `DC.type` `Dataset`, which makes Zotero save a Dataset rather than a web page.
- **What to cite.** The DOI once QED registered one (ADR 0002), which resolves to the page; the page
  until then. That is `cite-as`, `DC.identifier`, the plain text's address and `cite.cite_as`.
- **Keys.** `qed:{project}:{name}`, the same as the BibTeX key, the RIS `ID` and the CSL `id`. In
  the name, ASCII letters, digits and `_` stay, and so does a `.` before one of them; the first
  character stays only if it is a letter or a digit. Any other character is `-` and its code point
  in lower-case hex (`-27`, `-u03c0`, `-v01f600`), and a name whose key would start with `-` gets
  `_` first. A name with capitals ends in `-x` and the hexadecimal mask of which of its ASCII letters
  are capitals. A slug of lower-case letters, digits and `_` joined by single `.` or `-` stays as
  it is; any other gets `_` and is escaped. Every key decodes back to its project and name, with or
  without case, so no two theorems share one in BibTeX, biblatex or pandoc, and every key is valid
  in all three without braces. The cost is a suffix such as `-x1` on most names.
- **Escaping.** BibTeX writes LaTeX's special characters escaped and braces as
  `\textbraceleft{}` and `\textbraceright{}`, so an entry's braces always balance. RIS and Dublin
  Core values are one line: control characters and U+2028 and U+2029 become spaces. CSL JSON puts
  the title in `<span class="nocase">`, CSL's mark for text a style must not recase, unless it
  holds `<` or `>`: there the span is left out, which a name holding `</span>` could close. A Lean
  name holding `<i>` and the like is still read as markup by CSL processors; no form avoids it.
- **Addresses.** `{page}/cite.bib`, `cite.ris`, `cite.csl.json`, each with its media type,
  `X-Robots-Tag: noindex` and `Link: <page>; rel="describes"`. The page's address answers the same
  when `Accept` names a format exactly; a wildcard, an unknown type or no header keeps the HTML,
  and every answer there varies by `Accept`. A theorem QED does not list has no citation.
- **The page.** One tab per format in the Cite block, after the WAI-ARIA tabs pattern, built by the
  script from panels that without it show one after another under their headings. Each format has
  a copy button and a link that downloads its file. The block tells readers to import a file into
  a reference manager and that one that saves the page records no author. FAIR Signposting level 1
  in the `Link` header; the JSON record answers with `describes`.

## Alternatives

- **`citation_*` (Highwire) tags.** Zotero reads them best, but docs/distribution.md and ADR 0002
  rule them out. Whether QED should carry `citation_doi` once DOIs exist is the owner's question;
  this ADR does not change either rule.
- **CSL `software`.** The schema's type for software, read by citeproc and pandoc, but Zotero
  refuses the file. CSL `document` is accepted too, but Zotero's document keeps no version.
- **RIS `M1`** (the specification's place for type information, a program's system in Zotero).
  pandoc does not read it; `PB` reaches both.
- **`DC.creator` with a trailing comma** ("Mathlib contributors,"). Zotero would keep it whole, but
  every other reader would show the comma.
- **A hash in every key.** Unique with high probability, never with certainty, and unreadable.
- **CSS-only tabs with radio buttons.** They work without the script, but a screen reader announces
  radio buttons, not tabs.
- **A redirect from the page address to the file for a citation `Accept`.** One more round trip,
  and clients that do not follow redirects get nothing.

## Testing

- Unit tests in `cite.rs`: each format of a verified theorem and of a conditional disproof with a
  DOI; a decoder that reads every key back, in its case and folded, for primed, Unicode and hostile
  names; pandoc's key grammar; hostile values in every format.
- `biblatex` (typst, MIT or Apache-2.0, 20 releases since 2020, 5.8 million downloads, no RustSec
  advisory) is a dev-dependency only: the tests read every BibTeX entry back. It reads `\{` as an
  escaped brace where BibTeX does not, so the test also counts the entry's braces.
- RIS: every line is checked against the line syntax and the tags QED writes. The one RIS parser
  found on crates.io, `biblib`, was first released in January 2025 and would add two crates.
- CSL JSON is checked against the official `csl-data.json`, vendored under
  `crates/qed-web/tests/fixtures/csl` with its MIT licence, with QED's own schema checker.
- `crates/qed-web/tests/cite.rs` checks the page, the files, `Accept`, the headers, the API and MCP
  record, and that every seeded theorem has its own key, valid for pandoc and distinct in lower
  case. `check_site.py` checks the tabs in Chrome with the keyboard.
- By hand, recorded in the review answers of issue #13: pandoc with `--citeproc` on each format,
  and BibTeX with `plain.bst` on five entries whose names differ only by a prime, by case or by
  Unicode.

## Consequences

- A citation names the theorem's authors, and the DOI (ADR 0002) names QED's verification record,
  whose creator is QED. A reference manager that resolves the DOI gets DataCite's metadata, not the
  page's. The owner may want the two to agree before DOIs go live.
- A saved page has no author until issue #21 gives persons.
- RIS cannot hold a group's name that has a comma in it: readers split it at the comma into a
  family and a given name.
