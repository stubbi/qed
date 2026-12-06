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
| Design beyond the hero | Open | Further iteration required |
| Production integration | Implemented | Server-rendered page, separate self-hosted decorative module; ADR 0010 |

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
| Header | Sign in | `/auth` |
| Footer | About | `/about` |
| Footer | GitHub | The configured QED repository URL |

Use plain text links. Keep the header quiet and aligned with the mark. The three new destinations
may return 404 until their pages are built. Do not substitute existing pages for these routes.
The footer contains only About and GitHub. Keep it within the same viewport as the hero, aligned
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
show **Theorem name or keywords** and hold the background. Stop example changes on hover, typing,
reduced motion, a hidden page or an offscreen hero. Do not add a blinking caret.

Typography, spacing and control treatments must be reviewed at 390 and 1280 pixels.
Check text against the brightest moving regions and with keyboard focus visible.
Follow WCAG 2.2 AA and the plain writing rules in [AGENTS.md](AGENTS.md).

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

| Resource | Maximum, enforced by the landing test |
| --- | --- |
| Home HTML | 16,384 bytes uncompressed |
| Shared stylesheet | 80,000 bytes uncompressed |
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
