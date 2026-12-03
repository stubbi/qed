
fix-experience: AGT-7, "clamped limits must say they were clamped". No limit is clamped any more,
so there is nothing to report as clamped. MCP checks every argument against its input schema
(`crates/qed-web/src/schema_check.rs`), and a limit outside the schema's range is refused with
`bad_request`, the range and the value, the same as REST already did for `/theorems` and
`/log/entries`. `statements/find` over REST clamped its limit to 50 silently; it now refuses too.
Evidence: `crates/qed-web/tests/openapi.rs` sends `search_theorems {"limit": 500}`,
`{"limit": 0}` and `find_statement {"limit": 500}` and expects "limit must be from 1 to 50; it
was 500." (and 0); `GET /api/v1/statements/find?...&limit=500` answers 400 and fits the error
schema. Silent clamping is gone in both interfaces, which is what made them disagree.

fix-experience: SEO-4, the verdict line and the strips. The copy no longer claims six kernels
(`7974084`). The theorem page's "N of M kernels accepted", `strip_label` and the preview strips
still count advisory kernels as accepted; they read the data whose `counts` flag the engine
branch changes, so that part stays with the engine branch's SEO-4 fix. The API already sends
`counts` on every kernel verdict (`9b23df1`), so the page can use it once the data is right.

integration: SEO-4, the part handed over above, is fixed in `95d0c66`, not answered: the verdict
line, `strip_label`, the strips and the preview images count only kernels whose `counts` is true
("2 of 2 counted kernels accepted; 4 advisory kernels also ran"), the API has `kernels_advisory`
beside `kernels_accepted`, and advisory marks are drawn faint. Evidence:
`crates/qed-core/src/read/kernels.rs` test `advisory_kernels_are_not_counted`, and the qed-web tests.
The engine branch answers no other round 1 finding as "not a defect".
