# ADR 0051: Handles live at the root

Status: accepted (18 Dec 2026). Amends ADR 0013, which put profiles at `/@login`.

## Context

A profile is the address people share. `qedsquare.com/@ada` carries a symbol that adds nothing, and
a handle is already a short name that people type. The site's own pages also live at the root
(`/explore`, `/learn`, `/settings`), so a handle and a page can ask for the same address.

## Decision

A profile is at `/{name}` in lower case. A handle is 2 to 39 lowercase letters, digits and single
hyphens. A GitHub owner without an account has the same page at `/{login}`, with the login in lower
case.

`qed_core::names::RESERVED` lists the names of QED pages and the names kept for pages to come. Sign-up
refuses them with "That name is reserved for a QED page. Choose another handle." A test collects the
first segment of every route in the page router and fails when one is not on the list. The list only
grows.

`/@{login}` stays as a permanent redirect (308) to `/{login}`, and so does the markdown copy
(`/@{login}.md`). Upper case in the address redirects to lower case.

A name that is reserved keeps `/@{name}`. This covers an existing handle that a later addition to the
list took, and a GitHub owner whose login is a reserved name. Their page, its canonical address and
every link to it use `/@{name}`, and `/{name}` keeps serving the site's page. Every link to a profile
is built by `qed_core::read::owners::page`, which makes the choice in one place.

## Consequences

- The address of a handle does not change when the list grows past it, because the old address works.
- A new route at the root needs a name on the list first. The test enforces it.
- Sub-pages of a profile can live under `/{name}/...`.
- Search engines follow the 308 and replace the old addresses. The sitemap lists the new ones.
