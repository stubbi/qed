# QED canonical domain migration

**Goal:** Publish QED at `https://qedsquare.com` and forward the purchased aliases there.

The deployment first adds routes and separate certificates for each new domain while
`qed.so` remains canonical. After DNS and certificates are ready, GitOps changes the
web and worker `QED_BASE_URL` to `https://qedsquare.com`.

- [ ] Return 308 redirects from the configured aliases, retaining the exact path and query.
      The configured canonical host never redirects to itself.
- [ ] Serve `/api`, `/api/*` and `/mcp` directly on `qed.so` after cutover. Existing CLI
      clients reject redirects, and cross-origin redirects can remove authorization.
      Keep MCP's explicit host checks and its stable `so.qed/qed` registry identity. (Superseded: the registry entry was published as
      `com.qedsquare/qed` on 6 Dec 2026.)
- [ ] Recognize the new public domain as production without depending on `QED_ENV`.
      Production rejects development fixtures and development signing keys.
- [ ] Update public examples, CLI and DOI defaults, preview-image labels and the
      production check. Keep job labels, bucket names and sealed evidence unchanged.
- [ ] Run redirect and compatibility regressions, the Rust checks and the pipeline suite.
- [ ] Obtain two clean independent review rounds before shipping through the merge train.

The primary alternative is ingress-level redirection. The app owns migration redirects
because HTTP 308 preserves the request method and body, while the deployed Traefik
redirect middleware uses 301. Existing ingress redirects stay in place during preparation;
the final deployment routes aliases to the app. Certificates stay separate by domain so
one pending registration cannot prevent renewal for an existing name.
