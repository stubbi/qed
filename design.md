---
name: QED
status: evolving
---

# QED design

This is the reference for QED's visual design. It records approved decisions as we iterate.
The product and engineering rules in [AGENTS.md](AGENTS.md) still apply.

## Decision status

| Area | Status | Decision |
| --- | --- | --- |
| Identity | Selected | QED with the stronger end-of-proof square (study C); compact Q and square |
| Hero background | Approved | The actual Milky Way component, with its original composition and motion |
| Background colour | Approved | Original copper palette |
| Search hierarchy | Selected | Registry layout; a prominent search field below one title |
| Copy voice | Approved | Short factual wording; avoid formulaic reassurance and repeated brand attribution |
| Hero typography | Approved | STIX Two Text for the mark; IBM Plex Sans for the interface |
| Hero title | Approved | The proof registry |
| Header | Approved | Explore, Connect your agent, Sign in |
| Footer | Approved | About and GitHub, inside the hero viewport |
| Result counter | Approved | Exact grouped count below search; label verified Lean results |
| Search examples | Approved | Whole phrases fade and drift; pause during interaction |
| About opening | Approved | Building a foundation for science; accessible and reproducible research as the guiding belief |
| Interior pages | Selected | One document shell for every page; record pages with a rail; see [Pages](#pages) |
| One search component | Approved | The same field and suggestions on the hero, explore, the signed-in home and the header; `/` focuses it; see [Search field](#search-field) |
| Status in lists | Approved | One square and the status word; the re-check date on hover |
| Provenance on hover | Approved | No visible labels such as "author's docstring"; the source is named on hover |
| Corner radii | Approved | 2 px for controls, 3 px for containers |
| Design system | Approved | One set of tokens, radii, control sizes, page heads and patterns for every page; see [Design system](#design-system) |
| Tabs | Approved | One tab style: the active tab in weight 600 with a 2 px accent underline, inactive tabs muted |
| Theorem page | Approved | Laid out like a repository: breadcrumb, name with a status pill, the docstring as the description line; tabs Statement, Runs, Uses, Used by, Discussion as links with `?tab=`; the latest run on top of the statement; an About sidebar with dates, Lean, licence, commit and the one Source link, then DOI, Badge and For agents |
| Theorem menus | Approved | Copy, Cite (BibTeX, APA, RIS, CSL-JSON) and Reproduce (Lake, Check QED's record) as `<details>` menus that work without JavaScript; Escape closes them and returns focus |
| Run page | Approved | Result and a title from what the run records, a summary row, steps grouped as Build, Kernels and Evidence in plain words with counts or advisory tags; images and digests behind one disclosure |
| Explore | Selected | One page for browsing and search; fields as tags in a left rail; order tabs; result cards; see [Explore](#explore) |
| Production integration | Implemented | Server-rendered page, separate self-hosted decorative module; ADR 0010 |
| Home and profiles | Approved | Signed-in Home with three columns; profiles at `/{handle}` with an identity column and tabs; see [Following and Home](#following-and-home) and [Profiles](#profiles) |
| Learn | Implemented | The course at `/learn/lean-4-from-scratch`, linked from the footer, not the header; see [Learn](#learn) |
| Learn course page | Changed 2026-12-18 | Title, one line, one button and a sample certificate, then the episodes with one Up next row; see [Learn](#learn) and the [spec](docs/superpowers/specs/2026-12-18-course-page-design.md) |
| Learn episode page | Changed 2026-12-18 | Title and facts, the video, then one folding row per task with the first unsolved one open, and the next episode; each task also on its own page; see [Learn](#learn) and the [spec](docs/superpowers/specs/2026-12-18-episode-and-certificate-design.md) |
| Learn episode layouts | Changed 2026-12-18 | Side by side at 1200 px and wider, chosen with a switch and remembered; a playing video keeps playing in the lower right corner while the stacked page scrolls; see [Learn](#learn) and the [spec](docs/superpowers/specs/2026-12-18-episode-and-certificate-design.md) |
| Learn hints | Changed 2026-12-18 | Up to three hints that open in order, from a direction to the answer, replacing the one folded hint; see [Learn](#learn) |

## Character

QED is a registry of verified results across science. The background suggests a universe
that continues beyond the frame. It gives the site a sense of discovery.

The square marks a completed proof. The surrounding field gives it a larger setting.
Particles are decorative. They do not represent records, verdicts or the size of the registry.

## Identity

Use the word QED followed by a solid square. Follow the square's specific uses in
[AGENTS.md](AGENTS.md#brand). Keep verification marks legible over every surface.

The selected wordmark uses STIX Two Text at weight 600 with a baseline-aligned square.
At 28 px lettering, the square is 11 px on each side and the gap is 5 px. Scale these
proportions together. The compact mark is Q followed by the same end-of-proof sign on a
black square background. Use it for favicons, app icons and compact avatars. Keep the
full wordmark wherever it remains readable. The small-size cutoff and print minimum
remain open pending physical proofing.

In running text and in account names the name is written QED, with no typed square and no full
stop. The square is part of the drawn mark only; see [AGENTS.md](AGENTS.md#brand).

## Hero background

Use the actual Milky Way component by Hyperiux Vault. The implementation is
[milky-way.js](web/static/milky-way.js), generated from the pinned original source below.

Reuse the component. Do not replace it with a newly drawn galaxy or an approximate particle field.
The earlier Spiral and Star sea studies are superseded.

Preserve the original particle generation, distribution and density. Preserve the camera,
scale, pointer response and postprocessing. At widths of 640 px and above, preserve the
original placement. Below 640 px, move the outer galaxy group from x = −1.2 to x = 0 so
the copper field is visible in the narrow camera frustum. Keep the vertical position and
scale unchanged. Preserve the original orbital motion
and nebula simulation. Do not introduce a different centre or a black-hole treatment.

The background covers the whole hero. Keep the original edge softness and vignette.
The exact preview adds no gradient or tint over the animation. A still of the actual renderer
appears while the animated scene starts, including when JavaScript or WebGL is unavailable.
The home page preloads one still chosen for display density, viewport height and aspect ratio.
The captures preserve the original particle sizes at 1×, 1.5× and 2× render density;
the renderer caps the density at 2×. Sprite sizes are capped in device pixels, so the look
depends on the render density. The renderer therefore draws at the density of the displayed
still, and a display at 1.25× or 1.75× matches its still exactly. Start loading the animated
renderer without waiting for idle time or the window load event.

The handoff from the still to the animation must not be visible. Every still is frame zero:
the scene after the component's warm-up, before any time has passed. The renderer runs its
warm-up with time held at zero and keeps its canvas hidden until it holds that frame. It then
shows the canvas with the framing of the displayed still: the same scale, the same window for
the edge blur and vignette, and the same particle size. A 400 ms crossfade runs on that held
frame. Time then starts from rest and reaches full speed after 1.6 s, while the framing returns
to the original over 3 s, both on a smootherstep curve. A slow change at the edges of the view
goes unnoticed. After that the original renderer runs unchanged. While motion is held
(pause, search focus, reduced motion, a hidden page) the still stays in place, since it shows
the same frame. Without a displayed still the canvas appears as soon as it holds frame zero.

### Component settings

| Property | Approved value |
| --- | --- |
| `particleSize` | `0.6` |
| `rotationSpeed` | `0.35` |
| `mouseInfluence` | `true` |
| `backgroundColor` | `#000000` |
| `coreColor` | `#f5f5ff` |
| `accentColor` | `#ffe6ad` |
| `outerColor` | `#e05c12` |

These are the original copper colours. They belong to the background. They do not establish
the colour of links, actions or verification states elsewhere on QED.

Copper is the selected palette. Production has no palette selector.

### Interaction and motion

Keep the original gentle pointer response. Text entry and navigation must remain usable.
Provide a way to pause the background. Honour reduced motion and stop work when the page
is hidden or the hero is outside the viewport.

Hold the existing scene during search focus. Resume from the same orientation and simulation
time. A pause must never remount the scene, regenerate particles or reset its clock.

The selected hero has no review controls, palette selector, status readout or debug text.
A quiet **Pause** text action in the lower corner remains discoverable with a mouse, touch and
keyboard. It becomes **Resume** when paused. This meets the pause requirement for continuous
decorative motion; stopping only while an input has focus does not. The skip-to-search action
appears on keyboard focus. Reduced motion keeps the still frame and hides the redundant pause action.

## Typography

Keep the existing font pairing, using the files in `web/static/fonts`.

| Role | Typeface | Hero treatment |
| --- | --- | --- |
| QED mark | STIX Two Text | 600, 28 px; 5 px gap before an 11 px solid square |
| Hero title | IBM Plex Sans | 600, up to 64 px; 1.08 line height; tracking −0.045 em |
| Navigation | IBM Plex Sans | 400, 13 px desktop; 12 px narrow screens |
| Search input | IBM Plex Sans | 400, 20 px desktop; 16 px narrow screens |
| Search action | IBM Plex Sans | 600, 15 px desktop; 13 px narrow screens |
| Count and qualifier | IBM Plex Sans | 14 px desktop; 13 px narrow screens; tabular digits |
| Lean code elsewhere | JetBrains Mono | Follow the existing code treatment |

The title scales with the container. Do not shrink editable text below 16 px. Keep a 44 px
minimum hit area on the mark and navigation. These choices establish the hero, not a complete
type scale for every page.

## Words and voice

Write as a careful human editor. Follow the writing rules in [AGENTS.md](AGENTS.md#writing).
Use specific nouns and ordinary language. Each line must add useful information.

The hero gets one title and, if needed, one short factual qualifier. Search is its main action.
Remove explanatory paragraphs that repeat the title. Keep the verification explanation with
the evidence or the sections that explain the registry.

Use **verified Lean results** for the aggregate below search. A result is the formal claim with its
checked proof, including theorems and lemmas across QED's fields. The counter counts result
records, never proof attempts, verification runs or supporting definitions. A statement is the
claim being checked; a proof is its evidence. Use those words in their specific contexts.

The line **Lean results, verified by QED** was rejected. It sounds formulaic and repeats the
brand as reassurance. Avoid that pattern in hero copy. Explicit attribution belongs where it
clarifies who performed a particular verification.

Cut generic promises, promotional superlatives and rhetorical flourishes. Do not end a
straightforward description with a second clause that congratulates QED. Do not repeat the
same idea in an eyebrow, headline and paragraph. The interface must sound like QED's plain
scientific registry throughout.

The selected [Registry hero](web/templates/home.html) uses **The proof registry**.
There is no eyebrow or explanatory hero paragraph. The search field and the short count line
carry the remaining information.

### Brand voice and editorial standard

Write from the perspective of the people who do the research. Their proofs belong to their
projects. They choose when to publish a checked revision, and other researchers can return to
that revision and reproduce its verification. QED keeps the record. The story should reflect
this model of contribution and reuse; avoid describing QED primarily as a collector of other
people's repositories.

The brand rests on the belief that research depends on accessibility and reproducibility.
Use the founder's own language where it expresses that belief. Give the reader enough context
for its importance to be clear, without manufacturing a dramatic story or a grand promise.

AI-written prose often relies on abstract nouns, repeated sentence structures and unnecessary
clauses. For each copy pass:

- Put a person or a specific thing at the centre of the sentence. Prefer a verb that says what
  happens to a noun that describes the process in abstract terms.
- Give each sentence a reason to be there. Cut repeated assurances, generic conclusions,
  decorative headings and explanatory phrases that add no fact.
- Let the subject determine the rhythm. Do not force every paragraph into the same structure or
  every section into a slogan followed by an explanation.
- Use a real example when it helps the reader understand the work. Keep technical terms when
  they are necessary. Never invent an anecdote, testimonial or claim to make the writing sound
  more human.
- Read the copy aloud. It should sound like a careful researcher or founder speaking about work
  they know. The approved opening sets the register for the rest of the site.

Apply the writing rules in [AGENTS.md](AGENTS.md#writing) throughout. The aim is to write with
specificity and a recognizable voice, not to satisfy a particular AI detection score.
The editorial guidance draws on [Reinhart et al., 2025](https://doi.org/10.1073/pnas.2422455122)
and [GOV.UK's clear language guidance](https://guidance.publishing.service.gov.uk/writing-to-gov-uk-standards/tone-of-voice/clear-language/).

### About opening

The approved opening of the [About page](web/templates/about.html) is:

> Building a foundation for science.
>
> Research depends on the ability to access and reproduce the work of others. That principle must hold in the age of machine-made proofs. We are building QED as a public record of verified results in Lean.

Use “a foundation” to express the ambition of QED as part of scientific infrastructure.
The shared belief is that research depends on access and reproducibility. Keep the language
close to that conviction. The section index underlines the section in view. It follows scrolling and native fragment links.
The links remain usable without JavaScript.

### Press

The [press page](web/templates/press.html) follows the About document shell: charcoal
surface, warm white ink, IBM Plex Sans headings and 4.8% gutters. It presents the full
wordmark on light and dark surfaces, and the compact mark for icons and avatars. SVGs
are font-independent outlines. PNGs are 1200 px wide for wordmarks and 512 px square
for the compact mark. Each file is downloadable, and a ZIP contains all six assets
and guidance. The press page is linked from About and the registry footer. The home
footer remains About and GitHub.

Regenerate the assets from the selected identity and the compact favicon with
`web/tools/build-press-assets.py` (Python with fonttools 4.61.1 and `rsvg-convert`).
The stable URLs under `/static/press/` are for external downloads. The page previews
use the hashed asset URLs. A public contact address can be set with `QED_PRESS_EMAIL`.

### Header and footer

| Position | Label | Destination |
| --- | --- | --- |
| Header mark | QED and square | `/` |
| Header | Explore | `/explore` |
| Header | Connect your agent | `/connect` |
| Header | Sign in | `/auth`; once signed in, **@handle** to the profile |
| Header, signed in | New proof | `/workspace` |
| Header, interior pages | The search field | `/explore`; below 600 px a search icon |
| Footer | About | `/about` |
| Footer | Learn | `/learn`, which leads to the course |
| Footer | Lean versions | `/toolchains`, the Lean releases QED checks and their kernels |
| Footer | GitHub | The configured QED repository URL |

Use plain text links. Keep the header quiet and aligned with the mark. The link of the current
section, in the header or the footer, is underlined in ink and carries `aria-current="page"`.
The home footer contains About, Learn and GitHub; the document footer adds Press and Lean versions. Keep it within the same viewport as the hero, aligned
to the side gutter. The lower corner pause action is an accessibility control, separate from
footer navigation.

## Layout and components

Use the selected Registry arrangement: left-aligned title, search field, then the count line.
The field is at most 760 px wide and 76 px tall, with 8 px internal padding. At narrow widths it
is 68 px tall with 6 px padding. Keep 4.8% side gutters. Respect device safe areas on all
four sides, including the header, focused skip link and footer in short windows.

The page occupies `100svh`. Header, hero content and footer fit together without normal scrolling.
Use smaller spacing in short windows. Preserve access to content under zoom; a very short viewport
may scroll when necessary to avoid hiding an action. Do not add another content section below
the footer.

| Token | Value | Use |
| --- | --- | --- |
| Search radius | 3 px | Outer search field |
| Action radius | 2 px | Search button and accessibility controls |
| Mark radius | 0 | Identity square |
| Search surface | `#f3f0e8` | Warm light surface over the copper field |
| Search ink | `#201d18` | Input text |
| Main text | `#f5f3ed` | Title and mark |
| Secondary text | `#dedbd4` | Count qualifier |
| Focus ring | `#e6c18e` | Visible keyboard focus, with dark separation from the image |

Keep the qualifier directly on the background. No rectangular fill, badge or card behind it.
Use a restrained text shadow for contrast against particles.

### Result count

Place the count in the qualifier line below search: **{exact count} verified Lean results**.
Use digit grouping, full integer precision and the singular at one. Do not abbreviate this line
to K or M. Reserve the final number's width so its label stays still during entry.

Use the database's count of public result records with `verified` status. Conditional records
have their own status and must not be added to a count labelled verified. Exclude fixtures,
queued work, failed runs and supporting declarations. Preserve the query's `counted_at` value.
The production page must render the final count on the server and work without JavaScript.

The entrance counts up once over about 950 ms, easing to the exact value. The accessible text
always contains the final number. Honour reduced motion and finish immediately if search takes
focus. Do not roll numbers continually while someone uses the page. No count animation is needed
when the real value is zero. Preserve every database integer exactly. Above JavaScript's safe
integer range, show the exact final value without a numerical count-up.

The production page uses the database summary and its counted date. The server caches that
summary for 60 seconds; summary views refresh every five minutes. It is not a continuously
ticking estimate. Production refuses databases containing development fixtures.
Development views filter fixtures out of this count and retain their development-data notice.

### Search examples

Use useful queries from the existing search: **infinitely many primes**, **Nat.Prime.two_le** and
**quadratic reciprocity**. The current refinement holds each phrase for 4.3 seconds, then uses a
short opacity and 5 px vertical transition. Animate only transform and opacity.

Examples are decorative hints, never input values. Keep a stable accessible label. On focus,
show **Search theorems** and hold the background. Stop example changes on hover, typing,
reduced motion, a hidden page or an offscreen hero. Do not add a blinking caret.

Typography, spacing and control treatments must be reviewed at 390 and 1280 pixels.
Check text against the brightest moving regions and with keyboard focus visible.
Follow WCAG 2.2 AA and the plain writing rules in [AGENTS.md](AGENTS.md).

## Design system

Every page outside the copper hero is built from the parts below. A new page or component reuses
them. When nothing fits, the new part is added here, with its tokens, in the same change. The
landing, the profile, the signed-in home and the record pages are the reference for anything this
section does not settle.

### Colour tokens

Colours are custom properties of `:root` and of the document shell `.qd`. Rules use the variable,
never the value. The hero keeps its own scoped `--qs-*` values. Older names in `:root` hold the same values as the shell's:
`--paper` is `--qa-paper`, `--ink-3` and `--line` are `--qa-muted`, `--accent` is `--qa-focus`.
New rules use the names below.
The avatar discs and the activity grid are palettes of their own and may share a value with a token.
The browser chrome takes the page colour `--qa-paper` on every page, the copper home included:
`theme-color` and the web manifest's theme and background colours are all `#10100f`.

| Token | Value | Use |
| --- | --- | --- |
| `--qa-paper` | `#10100f` | Page |
| `--qa-surface` | `#191917` | Fields, hover fill of outlined controls, boxed statements |
| `--card` | `#151514` | Cards, notes, empty states, the video frame, badges |
| `--code-bg` | `#1e1e1c` | Code blocks, Lean statements, logs, inline code |
| `--qa-ink` | `#f5f3ed` | Titles, names, values |
| `--qa-body` | `#c6c4bd` | Paragraphs, options, secondary links |
| `--qa-muted` | `#a6a49c` | Labels, counts, captions, dates |
| `--qa-rule` | `#343430` | Dividers, list rules, tab baseline |
| `--card-line` | `#2a2a27` | Card border |
| `--control-line` | `#45443f` | Tags, chips, notes, card hover border |
| `--control` | `#69675f` | Borders of buttons and fields; 3:1 against the page |
| `--light`, `--light-ink` | `#f3f0e8`, `#201d18` | Search fields, primary actions, chosen tags; hover `#fff` |
| `--qa-focus` (accent) | `#e6c18e` | Focus ring, active tab, conditional status, error border |
| `--good`, `--bad`, `--warn` | `#b5d6b2`, `#f1b5a9`, `#e6c18e` | Verdict and result words and marks |
| `--hl` | `rgba(230,193,142,.3)` | Marked query words, the targeted log line |

### Shape

| Radius | Use |
| --- | --- |
| 0 | The square, in every use |
| 2 px | Controls: buttons, fields, tags, chips, pills, code blocks, the header search, the focus ring |
| 3 px | Containers: cards, boxes, notes, notices, menus and suggestion lists, the hero and main search fields, which hold a button |
| 50 % | Avatars and the cells of the activity grid |

No other radius, and no fully rounded pill or counter. Separation comes from 1 px rules and
borders. Shadows mark only what floats above the page: the light search fields, every suggestion
list, and Learn's corner player.

### Controls

| Size | Height | Use |
| --- | --- | --- |
| Compact | 32 px | Tags, filter chips, tools inside a section (copy, find in log) |
| Side | 36 px | Actions in the profile's side column: Follow, Edit profile; full width there |
| Default | 44 px | Every other button and field, and links styled as buttons such as **More results** |
| Header field | 30 px | The header search, the one control smaller than 32 px, with a 44 px row around it |
| Large | 48 px | The one primary action of a form or page (Sign in, Verify privately, Reply, the press kit, back to top), and the fields of the narrow sign-in and settings column |

A primary action is light: `--light` with `--light-ink`, weight 600, hover `#fff`. Every other
button is outlined: transparent, a 1 px `--control` border, ink text, weight 600, hover
`--qa-surface`. A page has at most one primary action in view. A toggled control such as
**Following** keeps its outline and takes an ink border. Fields are `--qa-surface` with a
`--control` border and 16 px text, so phones do not zoom. Fields for Lean source are the
exception: 14 px JetBrains Mono, as code reads elsewhere, and Learn's proof fields keep their
border inside the ring. On focus the border clears and the 2 px
accent ring shows. No target is smaller than 24 px; a control standing on its own is 44 px.

### Focus and hover

The focus ring is 2 px in the accent, 3 px from controls and links in lists, 2 px from fields,
inside the tab for tabs. Hover underlines text links, fills outlined controls with
`--qa-surface`, turns light ones `#fff`, and brightens a card's border to `--control-line`.

### Page heads

| Kind | Pages | Head |
| --- | --- | --- |
| Display document | About, Connect your agent, Press | A label when it adds a fact (Connect shows its date; Press has none), title `clamp(40px, 5.3vw, 68px)`, lead 21 px; 86 px above and 89 px below, 55 and 45 px on phones |
| Interior page | Workspace, statement search, Lean versions, errors, sign-in, settings, discussion | Label 12 px above the title, title `clamp(32px, 4vw, 48px)`, lead 17 px in body ink 14 px below it; 28 px above, 16 px below 640 px |
| Record | Theorem, run, published proof, proof graph | Owner and repository as the label, the name in JetBrains Mono `clamp(22px, 3vw, 34px)`, the evidence line |
| Identity column | Profiles, their lists, the signed-in home | No page title; the name in the side column at 26 px |
| Course | Learn | As [Learn](#learn) records |

The label is 12 px muted text with 0.04 em tracking. A page has one `h1`.

### Sections, lists and boxes

- Section headings: 20 px, weight 600, under a 1 px rule, on record, interior and settings pages.
  Panels of the profile and the home use 16 px, and their small column headings 13 px muted.
  Display documents use `clamp(26px, 2.6vw, 34px)`.
- Lists are rows divided by 1 px `--qa-rule` rules, with no box. A boxed list (the home's columns)
  uses `--qa-surface`, a `--qa-rule` border and 3 px.
- Tabs: 44 px tall, 14 px, weight 600; inactive in muted ink, the active one in ink with a 2 px
  accent underline, on a 1 px rule. Each tab has its own address.
- Filter tags and chips are compact controls: 32 px, 13 px text, a `--control-line` border, 2 px
  radius; a chosen tag is light.
- Labels that only state a fact (**Claimed**, **Not claimed yet**, a course's facts) are 12 to
  13 px text in a 2 px box with a `--control-line` border; **Claimed** is light. A fixture's label
  takes the warning colour for its border and words.
- Notices: an error or a step that needs attention is a 3 px box with a 1 px accent border; a
  note in the flow of a record has a 2 px accent bar on the left.
- Disclosures fold secondary material under `details` with a plus sign that becomes a minus.
- Empty states lead with the outlined square at 10 px with a 1.5 px border.

### Squares

The square follows [AGENTS.md](AGENTS.md#brand). The mark's square is 11 px after the 28 px
wordmark. Status in a list is one 8 px square with the status word. The kernel strip appears only
on run pages, the run detail of a theorem and the releases of `/toolchains`, where each square is a
kernel of the release. Learn's progress squares and the certificate badge
are the only other uses.

## Explore

`/explore` is the page behind the header link. Browsing and search are one page: an empty query
browses, a query searches. The hero's search and the browser's site search lead here.
`/search` is statement search (`?mode=statement`); its old keyword links lead here. The page uses
the About document shell: charcoal surface, warm white ink, the same header and footer, 4.8%
gutters.

### Layout

| Area | Rule |
| --- | --- |
| Search | First element under the header, left-aligned, at most 880 px wide, 60 px tall (56 px below 760 px). The hero's warm light surface and dark Search action, with a 3 px radius. Placeholder **Search theorems**. Results load as the person types; suggestions open under the field ([Suggestions](#suggestions)); Escape closes them, then clears. |
| Count line | Below the search. Browsing: **{count} verified Lean results**, then conditional and the number first verified in the past 7 days. With a query or filters: the matching count, split into verified and conditional. Conditional records are never added to a number labelled verified. |
| Hint line | While the field is empty: **Popular this week** with the four searches the most visitors made in the past 7 days, or **Try** with fixed examples when fewer than three qualify. **Search by Lean statement** on the right. |
| Rail | 248 to 288 px on the left: Fields, then Status, then First verified. Every option shows its count for the current query and the other filters. Not sticky. |
| Results | Order tabs, a one-line caption that says what the order is, removable chips for the filters with **Clear all**, then the list. **Show more** appends the next 20. |
| Below 760 px | The rail becomes a full-screen sheet opened by **Filters · n**, with **Done**, **Clear all** and **Show {n} results**. A scrolling row of the top-level fields stays above the results. Without JavaScript the rail stacks above the list. |

### Fields and filters

Top-level fields are rows with their count. Their areas follow as tags with a muted count, ordered
by registry size so the order does not move while someone types. A field shows ten areas and
**Show n more areas** behind a disclosure. Choosing a field includes all its areas; choosing an
area replaces its field. Areas without a result are left out unless chosen. A chosen tag uses
the search surface `#f3f0e8` with ink `#201d18`; a chosen row has a 2 px inset bar in ink.
Status options carry a one-line explanation, and **What these mean** links the About page.
Every option is a link, so filtering works without JavaScript; with it, the list loads in place.
Explore has no project filter.

### Order

| Tab | Order | Shown |
| --- | --- | --- |
| Best match | Lean name matches first, then docstring and statement words; among close matches, the more used a little higher | Only with a query; the default then |
| New | Date QED first verified the result, newest first | Default without a query |
| Most used | Number of listed theorems whose latest declaration uses it | Always |
| Rising | Uses by theorems first verified in the past 30 days | Always |

Popularity comes from verified dependencies, never from page views. An exact Lean name is pinned
first under any order and marked **Exact name match**.

### Queries

A query matches the way people write and the way Lean names are written. Each word also matches
its plain English stem (`primes`, `prime`) and the token Mathlib's naming conventions use for it:
`divides` and `∣` find `dvd`, `≤` and `less than or equal` find `le`, `square root` finds
`sqrt`. Tokens of three letters or fewer match whole words, so `le` never finds `legendre`. In a
query of several words, filler such as `the`, `of` and `is` is not required. `"Quoted words"`
must stand together; `-word` leaves a word out.

When nothing matches every word, the search tries again with misspelt words corrected to the
nearest word the registry's names, titles and docstrings use, and says so above the list:
**Showing results for {query}** with **Search as typed**. A word being typed is never corrected,
because it starts a known word. Searches found this way are not counted as popular ones.

### Suggestions

A list box under the search field, in the ARIA combobox pattern, at most eight rows in groups:
**Searches** that complete what was typed (popular searches first, then words the registry uses,
taken after other words from the theorems those words find, so that each completion finds
something), **Theorems** whose Lean name matches (exact, then names that start with it, then the
most used), **Fields** whose names match, and **Search by Lean statement** when the text reads as
one. A Lean name with a dot or an underscore puts Theorems first.

| Rule | Value |
| --- | --- |
| Completion | The part typed in regular weight, the completion in 600 |
| Rows | 40 px tall, 44 px on touch screens; no scrolling inside the list |
| Explore | The search surface `#f3f0e8` with ink `#201d18`, group labels `#5f5a50`, active row `#e2dbcb`, border `#d9d2c3`, 3 px radius |
| Interior pages | The page's surface and ink, active row in the accent's soft colour |
| Keys | Down and Up move and copy a search into the field, past the ends back to the text typed; Enter picks; Escape closes and restores the text; Tab closes |
| Picking | A search runs; a theorem or statement search opens its page; a field filters by it |

The header search of interior pages has the same list. Without JavaScript the field is a plain
search field.

### Search field

One partial renders the field on every page. Placeholder **Search theorems**. The same
suggestions open under it at every size. Pressing `/` outside a text field focuses it.

| Size | Where | Rule |
| --- | --- | --- |
| Hero | The copper home | The hero's surface and Search action. The suggestion box matches the explore list. The field has no `required`, so an empty search opens `/explore`. This keeps the page within its 16,384-byte budget. |
| Main | Explore, the signed-in home | 60 px tall, 56 px below 760 px; 3 px radius, as the hero's |
| Header | Every other page | 30 px tall, at most 320 px wide, 2 px radius, with a `/` key hint. Below 600 px it becomes a search icon that links to `/explore`. |

Theorem suggestions name the project and show the use count, with the typed part marked.

### Result card

Lean name (JetBrains Mono, the link), then on the right one square with the status word and the first
verification date. The re-check date is in the hover title and read to screen readers. Then the author's
docstring in STIX Two Text italic, two lines at most, with no visible label; its source is the hover title. Then the
Lean statement in a code block, three lines at most: hypotheses in the muted colour, the
conclusion in full ink. Then the project as owner and repository, field, module and use. A disproof reads **Disproof of
{name}**. A conditional result names its reason, such as **Uses native_decide**, in `#e6c18e`.
Query words are marked where a word or a part of a Lean name starts. For a query, published QED
proofs that match come first in their own box, **Published on QED**.

The card uses the [design system](#design-system)'s tokens: `--card` with a `--card-line`
border that turns `--control-line` on hover, the statement on `--code-bg`, hypotheses in muted
ink, marked query words in `--hl`, and the conditional status and reason in the accent.

### Empty states

No match: the outlined square, the query, a fix with its count (**Search all fields**, **Remove the
filters**) and **Search by Lean statement**. An empty registry says **No verified results yet**
and links **Connect your agent**.

### Popular searches

A search counts once per visitor and UTC day, when it finds a listed theorem with every word as
typed: a form sent, a search picked from the suggestions, or a query the person typed and stayed
on for 2.5 seconds. Crawlers and clicks on **Popular this week** or **Try** do not count. The visitor is stored as 16 bytes of SHA-256 over the day's salt, the client address
and the user agent. The salt is random, is deleted the next day, and is stored nowhere else.
Counts older than 8 days are deleted. A search is offered when at least five visitors made it in
the past 7 days and it still finds a verified result with every word.

## Open statements

A theorem whose own proof is `sorry` is an open statement: Lean's kernels accept its statement,
and nothing proves it. One that rests on another declaration's `sorry` stays unlisted. Open
statements appear only under Explore's **Open** status, with the count line **{n} open statements
· each proof is sorry**. Their card reads **Open statement** where others show the status, and has
no kernel strip, because squares of accepted kernels would read as a proof. They are never
counted as verified and never indexed. When a later run proves the statement, it becomes a
verified result and keeps its page.
## Profiles

Every result names its owner and repository, as `owner / repository`, in the card's last row and
at the top of its page. The owner is the GitHub account that owns the repository, read from its
address, never from a name in a file or an email address. `/{handle}` is the profile of an account
or of a GitHub owner, in the document shell. `/@{handle}` redirects to it with 308, and stays the
address only of a login that is also a QED page name. Other letter cases of a login redirect to
the lower-case one.

At 1280 px the side column holds the identity: avatar, name, handle, biography, **Edit profile**
for the owner or **Follow** for everyone else, follower and following counts as links, then the
facts that are set (affiliation, location, website, GitHub, ORCID iD, joined date), then **Cite
these results**, the Atom feed and the JSON form. The main column has tabs with their own
addresses: Overview, **Results**, **Projects**, **Certificates**, and the lists **Followers** and
**Following**. The overview shows four numbers (verified, conditional, uses by other results, date
of the last check), **Pinned** results, the activity grid and **Recent activity**. The grid uses
round cells, never the square. At 390 px the avatar is 96 px beside the name, two numbers show,
and the grid is hidden.

The Certificates tab shows only when the account holds a certificate; otherwise its address
returns 404. Counts are exact up to 10,000 and then read **more than 10,000**. **Last checked by
QED** is the latest finished run of any outcome. Without a picture the avatar is the person's
initials on one of five coloured discs, chosen from the login, the same on the profile, in lists,
in the feed and in Settings. A picture someone removed stays removed; signing in with GitHub does
not restore it. GitHub pictures of unclaimed owners load under a fetch budget, so some show
initials first. Pinned results are chosen on their own Settings page, `/settings/pins`. An
account whose handle became reserved for a GitHub owner is offered a rename in Settings.

**Follow** is an outlined 36 px control in the side column. Once followed it reads **Following**
and its border turns to the ink colour; it never fills, so its words keep their contrast.

An owner nobody claimed shows the GitHub avatar, the login and **Not claimed yet** with a link to
sign in with GitHub. It has no biography, pins or edit action. A profile with no verified result
is not indexed and is not in the sitemap. QED has no pages for projects as such.

## Sign in

`/auth` is one narrow column in the document shell. **Continue with GitHub** is the primary action;
below a rule, **Email address** and **Email me a code**. A line under the GitHub button says what
QED reads. **Sign in with a passkey** follows when the browser supports passkeys,
and someone signed in can **Add a passkey**; both stay hidden without the script. `/auth/code` asks
for the six digits with a numeric, one-time-code field. Someone new
lands on **Choose your handle**, with the GitHub login suggested when it is free, and a name. The
handle of a GitHub owner QED lists is reserved for the person who signs in as that account. After
signing in, the header's **Sign in** becomes **@handle**, set by the script from `/auth/me`, since
pages are cached for everyone. A profile says **Claimed** by @handle once its person signs in, or
**Not claimed yet** with a link to sign in.

## Following and Home

Every profile has **Follow**, with the number of followers beside it; the script turns it into
**Following** for someone who follows the page already. Signed in, `/` is Home, and `/home`
redirects there. Home has three columns, in the document shell. On the left, **Your work**: the
account, **Your projects** with the outcome of each one's latest run in words, its counts and the date
QED last checked it, then **Recent runs** with their outcome in words (Passed, Rejected by one
kernel, Failed to build, QED fault, Queued, Running), and **Verify a repository**. In the middle,
the feed in three tabs with their own addresses: **Following** (`/`), **New across QED**
(`/?feed=all`) and **Your activity** (`/?feed=you`), paged by **Show older**. An account that
follows nobody opens on New across QED. On the right, the registry: the verified count, **People
to follow** with **Follow** or **Follow back**, **Most used in 30 days** and **Fields**. Below 768
px the columns stack: search, your projects and runs in a row that scrolls sideways, the feed, the
registry. When signed in, the mark leads to Home.

A feed entry names QED as the one that verifies: **{n} new results verified in owner/repo**, never
the owner as the subject. A re-check shows the run's outcome and Lean version and links the run;
it does not list which results changed.

## Discussions and forks

A result's page has **Discussion**, beside the aside **never changes the verdict**: the threads
with their author, comment count and last activity, then **Start a discussion** folded under a
`details` element. A thread at `/d/{id}` says whose words these are and that they never change
QED's verdict, lists the comments, and ends with **Reply**. Discussion pages are not indexed.
**Fork to prove it yourself**, beside the Lean statement, opens the workspace with a new draft that
restates the statement with `sorry` and names its source. A verified proof of the same statement
joins the result's other proofs.

## Learn

`/learn/lean-4-from-scratch` is the free video course, in the document shell. The header keeps
Explore, Connect your agent and Sign in; the course is linked from the footer as **Learn**.
The videos live on YouTube; each episode's page plays its video and holds its tasks, and the
manifest that drives both is `web/courses/lean-4-from-scratch.json` (docs/learn.md).

- **Course page.** Changed on 2026-12-18 ([spec](docs/superpowers/specs/2026-12-18-course-page-design.md)).
  It answers what this is, what you get and where to start, and nothing else. A hero in two
  columns (one below 900 px): the title (IBM Plex Sans 600, up to 60 px, 1.08, −0.045 em), one
  line **A free video course in {n} episodes** (14 px, tabular digits) and one solid button
  **Start episode 0.1**. Beside it, 400 px wide, a sample certificate in the certificate's own
  styles: the mark, **Your name** muted, the course with the square, and one foot line with the
  tasks of the certificate's path and an address whose ID can never be issued; an outlined
  **Sample** tag in its corner. No label, pills, sign-in line, teaser, how it works, certificate
  section or questions. With progress (drawn by `learn.js`, since the page is cached for
  everyone): **{done} of {n} tasks done**, **Continue with {code}** to the first episode not done,
  the learner's name when signed in, **{done} of {n} tasks solved** and a thin bar with one
  segment per required module. The Sample tag goes once the certificate is claimed. Every number
  comes from the course file or the learner's progress.
- **Episode list.** Under the hero after one rule, without heading, legend or intro. One group per
  module: number and name in a 260 px column on the line of the first episode, the episodes
  beside it (stacked below 700 px). Each row: code (JetBrains Mono 13 px, muted), title, status;
  40 px tall, 44 px on touch screens, hover surface `#191917`, 2 px radius. Status: a play mark
  and the length once the video is out, **Video soon** when only the tasks are, **Not out yet**
  otherwise, without a link. The one **Up next** row has the hover surface, a 2 px inset bar in
  ink, a muted **Up next** after the title and a small solid **Play, {n} min** or **Start** in
  place of the status: episode 0.1 on a first visit, the Continue target with progress. The
  optional modules follow under **Optional modules**, listed the same way.
- **Progress squares.** The square marks a learner's progress in the code column: filled when an
  episode is done (every task solved, or watched when it has none), an inner square when
  started. Rows show none until there is progress, and an episode not started shows none.
- **Episode page.** Changed on 2026-12-18 ([spec](docs/superpowers/specs/2026-12-18-episode-and-certificate-design.md),
  section 1). Stacked by default, up to 1000 px wide (Side by side, below, is the other layout). One line: the course name on the
  left, the previous and next codes (`← 1.1`, `1.3 →`) on the right. The title (IBM Plex Sans
  600, up to 36 px), one line of facts `{code} · {n} min · {k} tasks`, then the video, or a
  placeholder of the same size that says it is not out yet. Under it **Chapters**, folded, and
  the text action **Mark as watched** on the right. Then one row per task between rules, then
  the episode's Lean file as a small link, the module's quiz when it closes a module, and one
  surface (`#191917`, 3 px radius) with **Next episode**, its code and title and **Go to
  {code}**. On the last episode it leads to the course page, or to the certificate claim once
  the course is done. No breadcrumb, outcome line, rail of episodes, Tasks heading or progress
  line.
- **Each task.** A row is a `details`: the progress square, **Task {i}.** and the title in 17 px
  600, and on the right the stars, or **Solved** once solved, a chevron and **Open on its own**, which follows the summary in focus order whether the row is
  open or folded.
  Rows are 56 px tall. When the page loads only the first unsolved task is open, or the task the
  address names (`#task-2`); a solve opens the next unsolved one. The body: the requirements as
  short tags (13 px, 1 px rule, 2 px radius; "No sorry", "Standard axioms only", "Without
  `Nat.add_assoc`"), with the full sentences read to screen readers; then the input, the result
  under the button, the hints and the prompt.
  - *Lean*: the fixed Lean before the region joined to the field below it, the region as a
    native textarea (16 px, no wrapping, Tab leaves it), the fixed Lean after it labelled **QED
    adds this after your code**, **Check with QED** as the only button and **Lean playground**
    as a text link. Labels and how to fill the field are for screen readers. The fixed Lean is
    in the body colour at 15 px; a line that runs past the right edge fades there until it is
    scrolled to its end. The field starts at the starter's lines and four more, at least eight,
    and grows with the code up to 40 lines. A project task adds **Download the file** and **Load
    a file**. A task that needs Mathlib shows its Lean, one sentence that QED checks it once it
    has Mathlib, and the playground link, without a button.
  - *Questions*: a fieldset per question, **Check answers**; feedback under each question and a
    summary above that links to the questions to look at again and takes focus.
  - *Registry trace*: the entry, the run read (optional), axioms and kernels as checkboxes, the
    status as radios, **Check with QED**. *Pull request*: the address, **Check on GitHub**.
  - *Prompt*: the question, an optional note kept in the browser, and the video's answer folded.
- **Task page.** `/learn/{course}/{code}/{i}`, section 3 of the spec, up to 820 px wide. One line:
  `← {code} {episode title}` and **Task {i} of {k}**. The task's title as the h1 with its
  square, the stars and **Shown in the video at m:ss**, which opens the episode at the video;
  the player starts at that moment when pressed, and YouTube loads only then. Then the same body as in the list, with a field of at least 14 lines.
  After a solve: the result, then **Next: task {i+1}** or **Next episode**. It works without a
  script, has its own canonical address and is indexed when its episode is. Any other number is
  a 404 that names the episode's task count and links to it. Drafts, hint rungs and solved
  tasks are kept under the same keys on both pages.
- **Hints.** Up to three, each folded inside the one before so they open in order: a direction,
  the shape of the next goal, then the video's proof. Changed on 2026-12-18 from one folded hint:
  a first hint that gave the whole proof taught copying, and graded hints on demand are what the
  research supports (docs/research/learn-ux.md).
- **Results.** In place with the script, on the check page without it (which reloads every 15
  seconds while the check runs, with **Stop refreshing**, a link that works without a script).
  While checking: named steps and the seconds so far; the learner can keep editing. A check the
  server lost, or one still running after 400 polls, ends with "QED lost track of this check.
  Your code is still in the field. Check again." and the button works again; server errors are
  tried again, more slowly each time. Solved, on the surface with a 2 px green inset bar and no
  praise: **Solved.**, the task's requirements in full as small text, the Lean version and the
  theorems it built, the strip with one square per kernel of the run and **{a} of {k} counted
  kernels accepted**, with **; {n} advisory kernels also ran** when they did, as on a theorem
  page (the strip's text alternative names every kernel and its verdict, an advisory kernel's
  square short), the axioms, the log entry, and one small line that QED checked the Lean
  statement as written. Not solved: the requirements in full under the result line, then the learner's lines
  with bare numbers in a right-aligned gutter, the error's line marked and named "Error on line
  N" for screen readers, one plain sentence from a fixed table of Lean's messages, Lean's first
  message in full, and the goal left. A proof that stops early is reported by Lean at the `by`
  before the learner's code; the page says "Your proof ends before the goal is proved." and shows
  the end of their code, as it does for code left open that breaks the first line after it. No praise, no
  points, no streaks. One status message per task and change of state, never per poll.
- **Code.** Blocks and fields scroll inside themselves and never wrap; no ligatures.
- **Guests.** Nothing needs an account. The first thing a visitor records makes them a guest with
  an HttpOnly cookie. After a guest's first solved task in this browser, once, the line **Saved in
  this browser. Sign in to keep it on every device.** follows that task's result. Never for a
  signed-in learner, and not before `/progress` has answered that this is a guest.
  Signing in from a course page returns to it, and the progress moves to the account.
- **Video.** The page shows QED's own poster with a centred play button, 72 by 52 px (60 by 44
  under 520 px), solid `#f3f0e8` with a `#201d18` mark, as the approved episode page has it
  (changed on 2026-12-18). The poster holds only the mark, **{COURSE} · EPISODE {code}** and
  the address: the h1 above it names the episode, so the poster does not repeat the title or
  the outcome. The social card keeps the title. YouTube loads from
  `youtube-nocookie.com` on the first press, never before. Watching to the end marks the episode.
- **Side by side.** Spec section 2, changed on 2026-12-18. At 1200 px and wider, on an episode
  with tasks, the top line ends with a two-option switch **Stacked | Side by side** (13 px, 1 px
  rule, 2 px radius, the chosen option in ink). Side by side, the page grows to 1360 px: the
  title and facts line run across the full width, then the video, its Chapters and Mark as
  watched in a column of 54 %, held at the top while the tasks scroll beside it, 40 px apart. The
  first task row has no rule above and no top padding, so its title starts level with the
  video's top edge. The choice is kept in `localStorage` (`qed-learn:layout`) for every episode.
  Stacked is the default; below 1200 px, on an episode without tasks, and without a script the
  switch is not shown and the page is stacked.
- **Corner player.** Spec section 4, changed on 2026-12-18. Stacked layout only. While the video
  plays and its box has scrolled fully out of view, the same player is fixed in the lower right
  corner, 300 px wide (200 px up to 600 px), 16 px from the edges and above the safe area, with
  a shadow and a 44 px bar under it on the surface: **{code} at m:ss**, **Back to video** and a
  close button named **Close player**. The iframe stays where it is in the document and only
  its box changes to fixed position, so the video does not reload or lose its place; its place
  keeps its height. Playing is the player's own state from YouTube's iframe messages (playing
  or buffering); a paused or ended video does not float. Back to video scrolls up and gives the
  player focus; Close player and Escape pause it and return it. It slides in over 0.2 s, and
  appears without motion when motion is reduced. Its bar comes after the page content in
  focus order. Above an open on-screen keyboard it rises with the visual viewport, and when it
  would cover the Check button of the task the learner is in, it moves up above the button, or
  goes back into its place if there is no room.
- **Certificate.** A4 on its side (297 by 210 mm), light paper: the mark and the ID, a rule, the holder's name in
  STIX, the course with the square, its scope, then tasks solved, Lean version, date and where to
  check it. No signature and no seal: the evidence is the list of checks under it, each with its
  log entry. The holder's statement about AI tools is shown as theirs. **Add to LinkedIn**,
  **Share on LinkedIn**, **Copy link**, **Print or save as PDF**. Certificate pages are not indexed.
- **Badge.** On the Certificates tab of the holder's profile: a 68 px square tile with **L4** and the
  square, a strip of one small square per module, and the name and date beside it.

## Pages

Every page uses the document shell: header, one `main`, footer. A page leads with a small label,
one title and at most one short paragraph. Long explanations live on About, and a page links
there instead of repeating them.

**Record pages.** A theorem, a run and a published proof share one layout. The head holds the
owner and repository as a label, the name in JetBrains Mono as the title, and one evidence line:
kernel strip, status, date and a short count. Sections follow under ruled `h2`s in the order a
reader checks a result: the Lean statement, the kernels, the axioms, what it uses and what uses
it, the runs, how to check it yourself, how to cite it. Secondary material is folded under
`details` with a plus sign. The rail on the right holds the record's facts as a two-column list
and the JSON and Markdown forms; below 1000 px it follows the main column.

**Statement search.** `/search?mode=statement` has one field, **Lean statement, without the
proof**, and one button. Results use Explore's cards, each with one line that says how it matched.

**Workspace.** **Write a proof**: name, Lean version, source or file, an optional paper, and
**Verify privately**. Signed out, it shows **Sign in to write a proof**.

**Connect your agent.** One page for the MCP server, the REST API, the CLI, the data exports and
witnesses, with an index like About's and the Claude Code command first.

**Errors.** The status as a label, one sentence, and **Search the registry**.

QED has no pages for projects, sources, the log, submissions, collections or the queue. The
attestation chain stays public through `/api/v1/log/*`, `/data/log.jsonl` and `/log/key.pem`.

## Implementation reference

The original preview is pinned in
[milky-way-preview.original.html](web/vendor/milky-way-preview.original.html).
Its SHA-256 is `6d9bc719bbd780df422ba6e93d796c68714feda442e251df14a459d507bb1058`.

[build-hero.py](scripts/build-hero.py) mounts the original component, removes the source demo's
labels, and adds an adapter for pause and resume. Its frame gate preserves
elapsed time and clears pending frames instead of resetting the simulation. The visual effect is preserved. The adapter also updates the outer group position on viewport
resize, without remounting the scene.
Run `python3 scripts/build-hero.py` to rebuild the decorative module. `--check` verifies that the
committed module matches the pinned source and adapter.

The foreground lives in [home.html](web/templates/home.html), the scoped home section of
[site.css](web/static/site.css), and [landing.js](web/static/landing.js). The page is rendered by
[home.rs](crates/qed-web/src/pages/home.rs). Search submits a normal GET request to `/search`.

The component's source and licence are recorded in
[milky-way-LICENSE.txt](web/static/milky-way-LICENSE.txt).
Keep those notices with any reused code.

The reference bundles React and Three.js. [ADR 0010](docs/decisions/0010-hero-renderer.md) limits
that exception to the decorative renderer. The interface remains server-rendered and usable
without JavaScript. Other pages do not load the renderer. All assets are self-hosted at immutable
hashed URLs and compressed by the server. The strict Content Security Policy is preserved.

### Checks and budgets

`web/tests/landing.test.mjs` covers exact counts, early focus, held hints, manual pause, reduced
motion and browser restoration. `web/tests/milky-way.test.mjs` exercises the real bundled frame
gate through pause, resume, pending frames and a paused canvas resize. The Rust landing test uses
a real database and covers fixture exclusion, native navigation, metadata and asset delivery.

| Resource | Maximum, enforced by a test |
| --- | --- |
| Home HTML | 16,384 bytes uncompressed |
| Signed-in Home and profile HTML | 49,152 bytes uncompressed each |
| Shared stylesheet | 101,125 bytes uncompressed, as served |
| Site script | 34,000 bytes uncompressed |
| Landing controller | 14,000 bytes uncompressed |
| Decorative renderer | 450,000 bytes with gzip |
| Desktop still at 1× | 260,000 bytes |
| Desktop still at 1.5× or 2× | 600,000 bytes |
| Mobile still | 140,000 bytes |

The stills are frame zero of the pinned renderer, with the foreground hidden.
[capture-hero-stills.py](scripts/capture-hero-stills.py) captures each reference below at
display densities 1, 1.5 and 2 without downsampling and encodes WebP at quality 78, method 6.
The browser requests only one of the 57 files.

The camera keeps its vertical field of view, so the scene scales with the viewport height and
stays centred. Each still therefore reaches the widest aspect ratio of its group: `object-fit:
cover` scales it by height and crops its sides, exactly as the camera does. Narrow stills stay
below 640 px wide, where the galaxy moves to the centre. Only viewports wider than 2:1 below
640 px, or wider than 12:5 above, crop a still by width; there the first frame takes the
still's zoom and returns to the original during the ease. The closer a still's aspect ratio is
to the viewport's, the less the edge blur and vignette change during the ease. The groups are
narrow where common devices sit: phones in a browser with its toolbars between 11:20 and 5:8,
and tablets held upright below 17:20.

| Geometry | Aspect ratios | Reference in CSS pixels |
| --- | --- | --- |
| Mobile | below 11:20 | 480 × 870 |
| Compact mobile | 11:20 to 5:8 | 440 × 704 |
| Short mobile | 5:8 to 4:5 | 480 × 600 |
| Square mobile | 4:5 to 1:1 | 600 × 600 |
| Narrow landscape | 1:1 to 3:2 | 630 × 420 |
| Wide narrow landscape | from 3:2 | 632 × 316 |
| Portrait, below 1150 px tall | below 17:20 | 936 × 1100 |
| Tall portrait | below 17:20 | 1106 × 1300 |
| Short desktop | 17:20 to 5:3 | 750 × 450 |
| Medium desktop | 17:20 to 5:3 | 1084 × 650 |
| Desktop | 17:20 to 5:3 | 1500 × 900 |
| Tall desktop | 17:20 to 5:3 | 1668 × 1000 |
| Short wide | 5:3 to 2:1 | 900 × 450 |
| Medium wide | 5:3 to 2:1 | 1300 × 650 |
| Wide | 5:3 to 2:1 | 1800 × 900 |
| Tall wide | 5:3 to 2:1 | 2080 × 1040 |
| Short ultrawide | from 2:1 | 1080 × 450 |
| Medium ultrawide | from 2:1 | 1560 × 650 |
| Ultrawide | from 2:1 | 2160 × 900 |

Recapture every still with the script after any change that could alter frame zero: the
pinned source, the warm-up, the settings or the bridge's startup sequence.

The visual check covers 390 and 1280 pixels, light and dark appearance, reduced motion and visible
keyboard focus. Run `python3 crates/qed-web/tests/e2e/check_hero.py BASE_URL OUTDIR` with
Playwright and Chrome to check the visible field with and without the renderer. The check
samples the upper background band, compares the spatial luminance profile of the
still with the first live frame, verifies that only the selected still downloads, and
checks keyboard focus. It holds the page clock so frame zero stays on screen, and fails when
light differs by 4 % or the profile by 5 %; the measured handoff stays below 2 %. It includes ordinary, Retina, fractional-density, mobile,
portrait tablet, narrow landscape and ultrawide viewports. The copper hero keeps its dark surface in either system appearance.

## Maintaining this reference

Record an accepted decision here after each design iteration. Mark unresolved choices open.
Add concrete tokens and component rules as they are chosen. Do not promote an unselected
prototype into the design system.
