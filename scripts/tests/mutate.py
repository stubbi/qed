"""Weakens the pipeline one way at a time, each in a scratch copy, and checks that a test fails.

    python-ci scripts/tests/mutate.py

A test that passes whatever the code does protects nothing. Each mutation below is a change that
would let something unsafe reach production; the run fails when the tests do not catch one. It
first checks that the unchanged copy passes. Add a mutation with every new protection.
"""

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
IMAGES = ".github/workflows/images.yaml"
CI = ".github/workflows/ci.yaml"
TRAIN = ".github/workflows/merge-train.yaml"
GATE = "scripts/check-merged-pr.sh"
SIGN = "scripts/sign-image.sh"
PRODUCTION = "scripts/check-production.sh"
RELEASE = "scripts/release-images.sh"
REQUIRED = '\'["rust", "pipeline", "image (web)", "image (worker)", "image (verify)"]\''
FEWER = '\'["rust", "pipeline", "image (web)", "image (worker)"]\''

# (what it weakens, file, text, replacement, test module that must fail)
# The order in which scripts/smoke-image.sh starts its verifications, slowest first.
SMOKE_ORDER = """project v4.33.1-core accepted
project v4.33.1-core weaker
pair v4.33.1-core
project v4.36.0-core accepted
project v4.36.0-core weaker
pair v4.36.0-core
project v4.35.0-core accepted
project v4.35.0-core weaker
pair v4.35.0-core
project v4.37.1-core accepted
project v4.37.1-core weaker
pair v4.37.1-core
project v4.33.1-core linked
project v4.36.0-core linked
project v4.35.0-core linked
project v4.37.1-core linked
wait
"""

MUTATIONS = [
    ("the repack ignores the old library signature", "scripts/build-library-image.sh",
     'cosign verify "${source_identity[@]}" "$source_library" >&2',
     'cosign verify "${source_identity[@]}" "$source_library" >&2 || true', "test_library_repack"),
    ("the repack ignores the old library SBOM signature", "scripts/build-library-image.sh",
     'cosign verify-attestation --type spdxjson "${source_identity[@]}" "$source_library" >&2',
     'cosign verify-attestation --type spdxjson "${source_identity[@]}" "$source_library" >&2 || true', "test_library_repack"),
    ("the repack ignores a failed qualification of the published image", "scripts/build-library-image.sh",
     '--build-arg "QED_CANDIDATE_IMAGE=$image@$digest" . >&2',
     '--build-arg "QED_CANDIDATE_IMAGE=$image@$digest" . >&2 || true', "test_library_repack"),
    ("the repack accepts a different workspace", "deploy/environment/repack.sh",
     'compare_tree "$source/workspace" "$candidate/workspace"', ':', "test_library_repack"),
    ("the repack disregards Lake file timestamps", "deploy/environment/repack.sh",
     'compare_tree "$source/workspace" "$candidate/workspace"',
     'compare_tree "$source/workspace" "$candidate/workspace" --mtime=@0', "test_library_repack"),
    ("the repack accepts a different compiler at the same Git hash", "deploy/environment/repack.sh",
     'compare_tree "$old_toolchain" "$toolchain" --mtime=@0', ':', "test_library_repack"),
    ("the repack accepts copies instead of hard links", "deploy/environment/repack.sh",
     '[[ -f "$alias" && "$original" -ef "$alias" ]]', '[[ -f "$alias" ]]', "test_library_repack"),
    ("the repack accepts extra merged names", "deploy/environment/repack.sh",
     'cmp -s "$work/expected.sorted" "$work/actual.sorted" || fail', 'true || fail', "test_library_repack"),
    ("the repack accepts a changed new manifest", "deploy/environment/repack.sh",
     'cmp -s "$candidate/library.json" "$work/new.json" || fail', 'true || fail', "test_library_repack"),
    ("the linked build accepts a writable dependency root", "deploy/environment/repack.sh",
     '[[ -d "$pkg" && ! -w "$pkg" ]]', '[[ -d "$pkg" ]]', "test_library_repack"),
    ("the image qualification skips the full identity check", "deploy/environment/Repack.Dockerfile",
     "/recipe/repack.sh verify", "/recipe/repack.sh qualify", "test_library_repack"),
    ("the linked project executes as root", "deploy/environment/Repack.Dockerfile",
     "USER 65534:65534", "USER 0", "test_library_repack"),
    ("the resumed candidate ignores its identity", "scripts/build-library-image.sh",
     "|| fail 'resume candidate identity differs'", "|| true", "test_library_repack"),
    ("the resumed candidate ignores the original recipe", "scripts/build-library-image.sh",
     "|| fail 'resume recipe changed'", "|| true", "test_library_repack"),
    ("the image qualification skips the linked project", "deploy/environment/Repack.Dockerfile",
     "/recipe/repack.sh qualify", "/recipe/repack.sh verify", "test_library_repack"),
    ("the linked project does not repeat the no-build check", "deploy/environment/repack.sh",
     "lake --no-cache --no-build build QedLinkedSmoke || fail 'linked project no-build failed'", ":", "test_library_repack"),
    ("the linked project leaves a changed dependency workspace", "deploy/environment/repack.sh",
     '[[ "$(tree_digest "$workspace")" == "$workspace_digest" ]] || fail', 'true || fail', "test_library_repack"),
    ("a module root in two library directories is merged (ADR 0032)", "deploy/environments/merge-libraries.sh",
     'if grep -Fxq -- "$module_root" "$seen"; then', "if false; then", "test_library_recipe"),
    ("a library takes a root of the toolchain (ADR 0032)", "deploy/environments/merge-libraries.sh",
     'if [ -e "$toolchain_lib/$module_root" ] || [ -e "$toolchain_lib/$module_root.olean" ]; then',
     "if false; then", "test_library_recipe"),
    ("the merged library copies the packages' files (ADR 0032)", "deploy/environments/merge-libraries.sh",
     'cp -al "$entry" "$out/$name"', 'cp -a "$entry" "$out/$name"', "test_library_recipe"),
    ("the recipe puts every package directory on LEAN_PATH again (ADR 0032)",
     "deploy/environments/v4.33.1-fc-9097e2f9/build.sh",
     '"lean_path":["lib/lean"]', '"lean_path":["lib/lean","workspace/.lake/build/lib/lean"]', "test_library_recipe"),
    ("superseded main CI holds the queue", CI,
     '  cancel-in-progress: true\n', "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n", "test_actions_budget"),
    ("runtime dependency layers change their timestamp with every commit", "scripts/build-image.sh",
     '--build-arg SOURCE_DATE_EPOCH=0', '--build-arg "SOURCE_DATE_EPOCH=$(git show -s --format=%ct "$commit")"', "test_build_cache"),
    ("the runtime action checkout no longer names the exact run", CI,
     '          ref: ${{ github.sha }}\n', '          ref: main\n', "test_build_cache"),
    ("a web manifest's shared feature changes skip worker validation", "scripts/web-change.py",
     '        if name.endswith("/Cargo.toml"):\n            return "full"\n', "", "test_image_scope"),
    ("publication starts before dispatch permission is checked", IMAGES,
     "needs: [gate, preflight, release]", "needs: [gate, release]", "test_dispatch_preflight"),
    ("a dispatch preflight failure is ignored", IMAGES,
     "    name: Check dispatch installation permissions\n",
     "    name: Check dispatch installation permissions\n    continue-on-error: true\n", "test_dispatch_preflight"),
    ("an unchanged image is reused without proving the main CI jobs", "scripts/ci-image.sh",
     'length == 0\' <<<"$jobs"', 'length >= 0\' <<<"$jobs"', "test_image_scope"),
    ("a shared change takes the web-only image path", "scripts/web-change.py",
     'name.startswith(("web/", "crates/qed-web/"))',
     'name.startswith(("web/", "crates/qed-web/", "crates/qed-core/"))', "test_image_scope"),
    ("CI chooses image inputs against the head instead of the PR base", CI,
     '${{ github.event.pull_request.base.sha || github.event.before }}',
     '${{ github.sha }}', "test_image_scope"),
    # Actions minutes
    ("the merge train polls every ten minutes again", TRAIN,
     "    - cron: '41 */6 * * *'\n", "    - cron: '*/10 * * * *'\n", "test_actions_budget"),
    ("the production check runs twice an hour again", ".github/workflows/production-check.yaml",
     "    - cron: '7 */2 * * *'\n", "    - cron: '7,37 * * * *'\n", "test_actions_budget"),
    ("the train no longer starts when a draft is marked ready", TRAIN,
     "types: [labeled, ready_for_review, synchronize]", "types: [labeled, synchronize]", "test_pipeline"),
    ("the train skips a ship pull request that gets a new head", TRAIN,
     " ||\n       (github.event.action != 'labeled' && contains(github.event.pull_request.labels.*.name, 'ship'))",
     "", "test_pipeline"),
    # Images
    ("the verifier puts a directory in /opt the cloud worker does not mount", "deploy/verify/Dockerfile",
     "COPY --from=environments /opt/qed/environments /opt/qed/environments",
     "COPY --from=environments /opt/qed/environments /opt/qed-environments", "test_library_recipe"),
    ("the verifier drops a configured kernel from the mounted /opt tree", "deploy/verify/Dockerfile",
     "COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean",
     "COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean /usr/local/bin/qed-lean4lean", "test_library_recipe"),
    ("the verifier image omits the Lean import observer", "deploy/verify/Dockerfile",
     "COPY --from=lean /opt/qed-view-report/v4.33.1/bin/qed-view-report /opt/qed-export/v4.33.1/bin/qed-view-report",
     "", "test_view_report_wiring"),
    ("the verifier image omits the Lean4Lean import observer", "deploy/verify/Dockerfile",
     "COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report /opt/lean4lean/v4.33.1/bin/qed-lean4lean-view-report",
     "", "test_view_report_wiring"),
    ("an environment names a tool outside the mounted /opt directories", "deploy/verify/environments/env-v4.33.1-core.json",
     '"/opt/lean4lean/v4.33.1/bin/qed-lean4lean"', '"/usr/local/bin/qed-lean4lean"', "test_library_recipe"),
    ("the image build stops comparing qed-leanchecker with leanchecker", "deploy/lean/build.sh",
     '  sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n', "",
     "test_replay_lookup"),
    ("the image build stops comparing qed-lean4lean with lean4lean", "deploy/verify/Dockerfile",
     'sh /src/deploy/lean/replay/same-modules.sh bin/lean4lean bin/qed-lean4lean; ', "true; ",
     "test_replay_lookup"),
    ("the lookup comparison passes when upstream fails too", "deploy/lean/replay/same-modules.sh",
     'if [ "$(printf \'%s\\n\' "$a" | tail -n 1)" != "exit 0" ] || [ "$n" -lt 1 ]; then',
     "if false; then", "test_replay_lookup"),
    ("the lookup comparison uses one search-path directory", "deploy/lean/replay/same-modules.sh",
     "compare ok -v QedBeta\n", "", "test_replay_lookup"),
    ("the image build ignores a failed comparison of qed-leanchecker", "deploy/lean/build.sh",
     '"bin/$checker"\n  sh "$here/replay/same-verdicts.sh"', '"bin/$checker" || true\n  sh "$here/replay/same-verdicts.sh"',
     "test_replay_lookup"),
    ("the lookup comparison skips the fresh replay", "deploy/lean/replay/same-modules.sh",
     "compare ok -v --fresh Init.Data.Array.Lex.Basic\n", "", "test_replay_lookup"),
    ("the lookup comparison skips the toolchain's prefixes", "deploy/lean/replay/same-modules.sh",
     "compare ok -v Init.Data.Array.Lex\ncompare ok -v Std.Data.DHashMap.Internal\n", "", "test_replay_lookup"),
    ("the lookup comparison puts both packages in one directory", "deploy/lean/replay/same-modules.sh",
     "b/QedBeta b/QedBeta/One b/QedBeta/Two/Deep", "a/QedBeta a/QedBeta/One a/QedBeta/Two/Deep",
     "test_replay_lookup"),
    ("the lookup comparison passes programs that replay nothing", "deploy/lean/replay/same-modules.sh",
     ' || [ "$n" -lt 1 ]; then', "; then", "test_replay_lookup"),
    ("the lookup comparison passes an upstream that accepts any name", "deploy/lean/replay/same-modules.sh",
     'if [ "$(printf \'%s\\n\' "$a" | tail -n 1)" = "exit 0" ]; then', "if false; then", "test_replay_lookup"),
    ("the lookup comparison compares only exit codes", "deploy/lean/replay/same-modules.sh",
     '  if [ "$a" != "$b" ]; then',
     '  if [ "$(printf \'%s\\n\' "$a" | tail -n 1)" != "$(printf \'%s\\n\' "$b" | tail -n 1)" ]; then',
     "test_replay_lookup"),
    ("the lean stage goes on after a failed command", "deploy/verify/Dockerfile",
     'FROM debian AS lean\nSHELL ["/bin/bash", "-euo", "pipefail", "-c"]',
     'FROM debian AS lean\nSHELL ["/bin/bash", "-uo", "pipefail", "-c"]', "test_replay_lookup"),
    ("build.sh goes on after a failed command", "deploy/lean/build.sh", "\nset -eu\n", "\nset -u\n",
     "test_replay_lookup"),
    ("build.sh skips the comparison of qed-leanchecker", "deploy/lean/build.sh",
     '  sh "$here/replay/same-modules.sh"', '  false && sh "$here/replay/same-modules.sh"', "test_replay_lookup"),
    ("the lean4lean build goes on after a failed command", "deploy/verify/Dockerfile",
     "RUN git clone --quiet https://github.com/digama0/lean4lean .;",
     "RUN set +e; git clone --quiet https://github.com/digama0/lean4lean .;", "test_replay_lookup"),
    ("the image build ignores a failed comparison of qed-lean4lean", "deploy/verify/Dockerfile",
     "same-modules.sh bin/lean4lean bin/qed-lean4lean; ", "same-modules.sh bin/lean4lean bin/qed-lean4lean || true; ",
     "test_replay_lookup"),
    ("the lookup comparison ignores what the programs print as errors", "deploy/lean/replay/same-modules.sh",
     'out=$("$@" 2>&1)', 'out=$("$@" 2>/dev/null)', "test_replay_lookup"),
    ("the lean stage switches to a shell that goes on after a failed command", "deploy/verify/Dockerfile",
     "COPY deploy/lean /src/deploy/lean\n", 'COPY deploy/lean /src/deploy/lean\nSHELL ["/bin/bash", "-c"]\n',
     "test_replay_lookup"),
    ("the image build ignores a failed build.sh for v4.33.1", "deploy/verify/Dockerfile",
     "/opt/qed-export/v4.33.1 /src/lean4export; ", "/opt/qed-export/v4.33.1 /src/lean4export || echo failed; ",
     "test_replay_lookup"),
    ("build.sh exits 0 whatever failed", "deploy/lean/build.sh", "\nset -eu\n", "\nset -eu\ntrap 'exit 0' EXIT\n",
     "test_replay_lookup"),
    # One import for a run's modules (ADR 0026)
    ("the image build stops comparing qed-leanchecker's verdicts", "deploy/lean/build.sh",
     '  sh "$here/replay/same-verdicts.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n', "",
     "test_replay_verdicts"),
    ("the image build ignores a failed verdict comparison of qed-leanchecker", "deploy/lean/build.sh",
     '"bin/$checker"\nfi\nsha256sum', '"bin/$checker" || true\nfi\nsha256sum', "test_replay_verdicts"),
    ("the image build stops comparing qed-lean4lean's verdicts", "deploy/verify/Dockerfile",
     "sh /src/deploy/lean/replay/same-verdicts.sh bin/lean4lean bin/qed-lean4lean; ", "true; ",
     "test_replay_verdicts"),
    ("the lean4lean build stops checking the replay it copies", "deploy/verify/Dockerfile",
     "    sha256sum -c /src/deploy/lean/replay/lean4lean-replay.sha256; \\\n", "", "test_replay_verdicts"),
    ("the verdict comparison ignores exit codes", "deploy/lean/replay/same-verdicts.sh",
     '  [ "$old_status" -eq "$new_status" ] || fail "the exit codes differ"\n', "", "test_replay_verdicts"),
    ("the verdict comparison passes when upstream fails a run that should pass", "deploy/lean/replay/same-verdicts.sh",
     '      [ "$old_status" -eq 0 ] || fail "upstream did not pass it"\n', "", "test_replay_verdicts"),
    ("the verdict comparison passes a run in which no module was replayed", "deploy/lean/replay/same-verdicts.sh",
     '      [ "$(modules "$new" | wc -l)" -eq "$#" ] || fail "a module was not replayed"\n', "",
     "test_replay_verdicts"),
    ("the verdict comparison ignores lean4lean's count of checked declarations", "deploy/lean/replay/same-verdicts.sh",
     '      [ "$(count "$old")" -eq "$(count "$new")" ] || fail "they checked other declarations"\n', "",
     "test_replay_verdicts"),
    ("the verdict comparison takes any failure for the one the case names", "deploy/lean/replay/same-verdicts.sh",
     '      printf \'%s\\n\' "$old" | grep -qF "$what" || fail "upstream did not name $what"\n'
     '      printf \'%s\\n\' "$new" | grep -qF "$what" || fail "ours did not name $what"\n',
     '      printf \'%s\\n\' "$old" | grep -qF "$what" || fail "upstream did not name $what"\n',
     "test_replay_verdicts"),
    ("the verdict comparison no longer forges a proof", "deploy/lean/replay/same-verdicts.sh", "forge value QedBad QedBad.t False\n", "",
     "test_replay_verdicts"),
    ("the verdict comparison leaves out a module that refers outside its imports", "deploy/lean/replay/same-verdicts.sh",
     "check fails QedO1.w QedO1 QedU3\n", "", "test_replay_verdicts"),
    ("the verdict comparison leaves out a theorem whose twin another module imports", "deploy/lean/replay/same-verdicts.sh",
     "check fails QedTwice.same QedT1 QedOnT2\n", "", "test_replay_verdicts"),
    ("the verdict comparison runs each case in the order given only", "deploy/lean/replay/same-verdicts.sh",
     "    compare $reversed\n", "", "test_replay_verdicts"),
    ("the verdict comparison passes an upstream that fails without naming the problem", "deploy/lean/replay/same-verdicts.sh",
     '      printf \'%s\\n\' "$old" | grep -qF "$what" || fail "upstream did not name $what"\n', "",
     "test_replay_verdicts"),
    ("the verdict comparison leaves out a theorem two modules declare", "deploy/lean/replay/same-verdicts.sh",
     "check fails QedTwice.same QedT2 QedT1\n", "", "test_replay_verdicts"),
    ("the shared import gives a module every module read before it", "deploy/lean/replay/QedModules.lean",
     "  return (qed_private% Lean.Environment Lean.ImportState.mk) own order", "  return s", "test_replay_verdicts"),
    ("the shared import gives a module every module read so far, its own imports or not",
     "deploy/lean/replay/QedModules.lean",
     "  let order ← IO.ofExcept <| closure (fun m => map[m]?.bind main?) imports\n",
     "  let order ← IO.ofExcept <| closure (fun m => map[m]?.bind main?)\n"
     "    (((qed_private% Lean.Environment Lean.ImportState.moduleNames) s).map ({ module := · }))\n",
     "test_replay_verdicts"),
    ("a module's import closure stops at its direct imports", "deploy/lean/replay/QedModules.lean",
     "      visit d.imports\n", "", "test_replay_verdicts"),
    ("qed-leanchecker imports each module's imports again", "deploy/lean/replay/leanchecker.patch",
     "+  let s ← imports.state mod.imports\n", "+  let (_, s) ← importModulesCore mod.imports |>.run\n",
     "test_replay_verdicts"),
    ("qed-lean4lean replays with upstream's per-module import again", "deploy/lean/replay/lean4lean.patch",
     "+      match ← (replayShared imports m verbose compare (fuel := fuel)).toBaseIO with\n",
     "+      match ← (replayFromImports m verbose compare (fuel := fuel)).toBaseIO with\n", "test_replay_verdicts"),
    # A name a module's imports have (stubbi/qed#176)
    ("qed-leanchecker replays a module's constants without the check of names its imports have",
     "deploy/lean/replay/leanchecker.patch",
     "+  let newConstants ← match QedModules.toReplay env.toKernelEnv last.constNames last.constants with\n"
     "+    | .ok cs => pure cs\n"
     "+    | .error n =>\n"
     "+      throw <| IO.userError s!\"while replaying declaration '{n}':\\n{QedModules.alreadyDeclared n}\"\n",
     "+  let mut newConstants := {}\n"
     "+  for name in last.constNames, ci in last.constants do\n"
     "+    newConstants := newConstants.insert name ci\n", "test_replay_verdicts"),
    ("qed-lean4lean replays a module's constants without the check of names its imports have",
     "deploy/lean/replay/lean4lean.patch",
     "+  let newConstants ← match QedModules.toReplay env mod.constNames mod.constants with\n"
     "+    | .ok cs => pure cs\n"
     "+    | .error n => throw <| IO.userError s!\"at {n}: {QedModules.alreadyDeclared n}\"\n",
     "+  let mut newConstants := {}\n"
     "+  for name in mod.constNames, ci in mod.constants do\n"
     "+    newConstants := newConstants.insert name ci\n", "test_replay_verdicts"),
    ("a module may redeclare a theorem of its imports with another proof", "deploy/lean/replay/QedModules.lean",
     "t.type.equal p.type &&\n      t.value.equal p.value && t.all == p.all",
     "t.type.equal p.type &&\n      t.all == p.all", "test_replay_verdicts"),
    ("a module may redeclare any name of its imports", "deploy/lean/replay/QedModules.lean",
     "    | some prev => unless sameTheorem ci prev do throw n\n",
     "    | some _ => replayed := replayed.insert n ci\n", "test_replay_verdicts"),
    ("the refusal of a redeclared name no longer reads as the kernel's verdict", "deploy/lean/replay/QedModules.lean",
     '  s!"(kernel) constant has already been declared \'{n}\'"', '  s!"constant has already been declared \'{n}\'"',
     "test_replay_verdicts"),
    ("the verdict comparison leaves out a redeclared theorem with another proof", "deploy/lean/replay/same-verdicts.sh",
     "check refused QedTwice.same QedDupT\n", "", "test_replay_verdicts"),
    ("the verdict comparison leaves out a redeclared theorem whose import's proof is sorry",
     "deploy/lean/replay/same-verdicts.sh", "check refused QedSorry.t QedDupS\n", "", "test_replay_verdicts"),
    ("the verdict comparison leaves out the same theorem redeclared", "deploy/lean/replay/same-verdicts.sh",
     'check kept "a theorem the imports have the same" QedDupI\n', "", "test_replay_verdicts"),
    ("the verdict comparison no longer forges the redeclared proof", "deploy/lean/replay/same-verdicts.sh",
     "forge value QedDupT QedTwice.same False\n", "", "test_replay_verdicts"),
    ("the verdict comparison takes a refusal that names another constant", "deploy/lean/replay/same-verdicts.sh",
     '        printf \'%s\\n\' "$new" | grep -qF "already been declared \'$what\'" ||\n'
     '          fail "ours did not name $what"\n', "",
     "test_replay_verdicts"),
    ("the verdict comparison takes any mention of the name for a refusal", "deploy/lean/replay/same-verdicts.sh",
     'grep -qF "already been declared \'$what\'" ||', 'grep -qF "$what" ||', "test_replay_verdicts"),
    ("a module may redeclare an imported axiom as a theorem", "deploy/lean/replay/QedModules.lean",
     "      t.value.equal p.value && t.all == p.all\n  | _, _ => false\n",
     "      t.value.equal p.value && t.all == p.all\n  | .thmInfo t, .axiomInfo p =>\n"
     "    t.name == p.name && t.levelParams == p.levelParams && t.type.equal p.type\n  | _, _ => false\n",
     "test_replay_verdicts"),
    ("the verdict comparison leaves out a theorem that redeclares an imported axiom",
     "deploy/lean/replay/same-verdicts.sh", "check refused QedAx.t QedDupA\n", "", "test_replay_verdicts"),
    ("the verdict comparison no longer makes QedDupA import the axiom", "deploy/lean/replay/same-verdicts.sh",
     "forge import QedDupA QedA0\n", "", "test_replay_verdicts"),
    ("the verdict comparison takes any ending for a refusal", "deploy/lean/replay/same-verdicts.sh",
     '        [ "$new_status" -eq 1 ] || fail "ours did not refuse it"\n', "", "test_replay_verdicts"),
    ("the verdict comparison takes a refusal for keeping the same theorem", "deploy/lean/replay/same-verdicts.sh",
     '        [ "$new_status" -eq 0 ] || fail "ours did not keep it"\n', "", "test_replay_verdicts"),
    ("the verdict comparison keeps the same theorem in a run that replays fewer modules",
     "deploy/lean/replay/same-verdicts.sh",
     '        [ "$(modules "$new" | wc -l)" -eq "$#" ] || fail "a module was not replayed"\n', "",
     "test_replay_verdicts"),
    ("CI no longer builds the verifier image", CI,
     "        image: [web, worker, verify]\n", "        image: [web, worker]\n", "test_pipeline"),
    ("the verifier image runs as root", "deploy/verify/Dockerfile", "USER 65534:65534", "USER 0", "test_pipeline"),
    ("the verifier is published on every release", IMAGES,
     "          for name in $RELEASE_IMAGES; do\n", "          for name in $IMAGES; do\n", "test_pipeline"),
    ("the verifier's inputs leave out its own crate", IMAGES, "    crates/qed-verify/**\n", "", "test_pipeline"),
    ("the verifier's inputs leave out the source crate", IMAGES, "    crates/qed-source/**\n", "", "test_pipeline"),
    ("the verifier's inputs leave out code it compiles", IMAGES,
     "    !crates/qed-core/src/read/**\n", "    !crates/qed-core/src/read/**\n    !crates/qed-core/src/run.rs\n",
     "test_pipeline"),
    ("the verifier builds with the database code its inputs leave out", "crates/qed-verify/Cargo.toml",
     'default-features = false', 'default-features = true', "test_pipeline"),
    ("the database code compiles without its feature", "crates/qed-core/src/lib.rs",
     '#[cfg(feature = "db")]\npub mod read;', 'pub mod read;', "test_pipeline"),
    ("CI and Images read different verify inputs", CI, "    crates/qed-verify/**\n", "", "test_pipeline"),
    ("CI reuses the worker image when only the verifier's inputs are unchanged", "scripts/ci-image.sh",
     '"$build" == true && "$image" == verify &&', '"$build" == true &&', "test_image_scope"),
    ("CI reuses the verify image when its inputs changed", "scripts/ci-image.sh",
     "if ((status == 1)); then build=false;", "if ((status <= 1)); then build=false;", "test_image_scope"),
    ("the choice of images ignores the verifier's inputs", RELEASE,
     'if [[ -n "$since" && -n "${!inputs:-}" ]]; then', "if false; then", "test_release_images"),
    ("the choice of images compares with a failed release", RELEASE,
     '"$DEPLOY_WORKFLOW" success)', '"$DEPLOY_WORKFLOW")', "test_release_images"),
    ("the hand-off normalizes ambiguous duplicate digest keys", IMAGES,
     '            [[ "$digests" =~ $pattern ]]\n', "", "test_pipeline"),
    ("the hand-off sends an incomplete release", IMAGES,
     "          if (( missing != 0 )); then\n", "          if false; then\n", "test_pipeline"),
    # Production secrets
    ("the hand-off reads the dispatch key outside environment production", IMAGES,
     "    environment: production\n", "", "test_pipeline"),
    ("a job on any branch reads the dispatch key", ".github/workflows/production-check.yaml",
     "        run: scripts/check-production.sh\n",
     "        run: scripts/check-production.sh\n      - env:\n          KEY: ${{ secrets['DISPATCH_APP_PRIVATE_KEY'] }}\n        run: true\n",
     "test_pipeline"),
    ("the hand-off also runs off main", IMAGES,
     "github.ref == 'refs/heads/main' && always() && needs.release.result == 'success'",
     "github.ref == 'refs/heads/main' || always() && needs.release.result == 'success'", "test_pipeline"),
    ("the dispatch token can write Cloud repository contents", IMAGES,
     "          permission-actions: write\n",
     "          permission-actions: write\n          permission-contents: write\n", "test_pipeline"),
    ("the hand-off dispatches a workflow off main", IMAGES,
     "-f ref=main", "-f ref=unreviewed", "test_pipeline"),
    ("the hand-off runs code from the repository", IMAGES,
     "    environment: production\n    permissions: {}\n    steps:\n",
     "    environment: production\n    permissions: {}\n    steps:\n      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1\n        with:\n          persist-credentials: false\n",
     "test_pipeline"),
    ("the merge train runs the pull request's script", TRAIN,
     "ref: main", "ref: ${{ github.event.pull_request.head.sha }}", "test_pipeline"),
    # Pins
    ("an action is pinned by tag", CI,
     "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1", "actions/checkout@v7.0.1", "test_pipeline"),
    ("a base image is pinned by tag", "deploy/web/Dockerfile",
     "rust:1.100.1-slim-trixie@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578",
     "rust:1.100.1-slim-trixie", "test_pipeline"),
    ("a tool is installed without its checksum", "scripts/install-ci-tools.sh",
     '  echo "$3  $work/$1" | sha256sum --check --quiet - || {', "  true || {", "test_pipeline"),
    ("a pull request writes the cache", CI,
     "if: github.event_name == 'push' && github.ref == 'refs/heads/main' && steps.cache.outputs.cache-hit != 'true'",
     "if: steps.cache.outputs.cache-hit != 'true'", "test_pipeline"),
    ("the Cargo cache no longer reuses compilation", CI,
     "            target\n", "", "test_pipeline"),
    ("an untrusted event can export the image cache", "scripts/build-image.sh",
     '"${GITHUB_EVENT_NAME:-}" == push', '"${GITHUB_EVENT_NAME:-}" != forbidden', "test_build_cache"),
    ("the cache export runs after a failed smoke test", CI,
     "if: steps.inputs.outputs.build == 'true' && matrix.image != 'verify' && github.event_name == 'push'",
     "if: always() && steps.inputs.outputs.build == 'true' && matrix.image != 'verify' && github.event_name == 'push'",
     "test_build_cache"),
    ("the exporter silently omits unsafe constants from its declaration inventory", "deploy/lean/qed-export/QedExport.lean.in",
     'initState env (if describeOut.isSome then ["--export-unsafe"] else [])',
     'initState env []', "test_export_inventory"),
    ("the project smoke no longer checks the unsafe declaration is unlisted", "scripts/smoke-image.sh",
     '          if grep -Fq "\\"name\\": \\"Cmp.runtimeOnly\\"" /tmp/a.declarations.json; then exit 1; fi\n',
     '', "test_export_inventory"),
    # The verify image's smoke test
    ("the smoke test judges verifications before they end", "scripts/smoke-image.sh",
     "project v4.37.1-core linked\nwait\n", "project v4.37.1-core linked\n", "test_smoke_image"),
    ("the smoke test verifies no pair in a new toolchain", "scripts/smoke-image.sh",
     "pair v4.37.1-core\n", "", "test_smoke_image"),
    # The qualification of a new or changed core environment
    ("the qualification ignores a failed replay", "scripts/qualify-environments.sh",
     '2>"$work/logs/$env.$root.replay.log" || return 1', '2>"$work/logs/$env.$root.replay.log" || true',
     "test_qualify_environments"),
    ("the qualification passes a replay in which a kernel did not run", "scripts/qualify-environments.sh",
     '      ([.steps[] | select(.kind == "kernel" and .counts and .verdict != "not_applicable") | .name]\n'
     '        | sort) == ([$e[0].kernels[] | select(.counts and .input == "export") | "kernel:" + .name] | sort)\n'
     '      and ', "      ", "test_qualify_environments"),
    ("the qualification replays Init alone", "scripts/qualify-environments.sh",
     "roots=(Init Lean)\n", "roots=(Init)\n", "test_qualify_environments"),
    ("the qualification needs every kernel to accept, advisory ones too", "scripts/qualify-environments.sh",
     '      and all(.steps[] | select(.kind == "kernel" and .counts and .verdict != "not_applicable");',
     '      and all(.steps[] | select(.kind == "kernel" and .verdict != "not_applicable");',
     "test_qualify_environments"),
    ("the qualification takes an advisory kernel's step for a counted one", "scripts/qualify-environments.sh",
     '      ([.steps[] | select(.kind == "kernel" and .counts and .verdict != "not_applicable") | .name]',
     '      ([.steps[] | select(.kind == "kernel" and .verdict != "not_applicable") | .name]',
     "test_qualify_environments"),
    ("the qualification runs the replays side by side", "scripts/qualify-environments.sh",
     'for env in "${envs[@]}"; do\n  replay "$env" || failed+=("$env")\ndone\n',
     'rpids=()\nfor env in "${envs[@]}"; do\n  replay "$env" &\n  rpids+=("$!")\ndone\n'
     'for i in "${!envs[@]}"; do\n  wait "${rpids[$i]}" || failed+=("${envs[$i]}")\ndone\n',
     "test_qualify_environments"),
    ("the qualification replays an environment whose counted kernels read no export",
     "scripts/qualify-environments.sh",
     "  if ! jq -e 'any(.kernels[]; .counts and .input == \"export\")' \"$dir/env-$env.json\" >/dev/null; then",
     "  if false; then", "test_qualify_environments"),
    ("the qualification ignores a changed kernel pin", "scripts/qualify-environments.sh",
     '      [[ " ${envs[*]-} " == *" $env "* ]] || envs+=("$env")\n', "", "test_qualify_environments"),
    ("the qualification takes a pin it names no environment for", "scripts/qualify-environments.sh",
     '  grep -q "^$name " <<<"$pins" || fail "$dockerfile pins $name, and no core environment is named for it here"\n',
     "", "test_qualify_environments"),
    ("the qualification leaves out v4.33.1, which runs v4.36.0's kernels as advisory",
     "scripts/qualify-environments.sh", "LEAN_4_36_0_SHA256 v4.36.0-core v4.33.1-core\n",
     "LEAN_4_36_0_SHA256 v4.36.0-core\n", "test_qualify_environments"),
    ("the qualification names no environment for the lean4lean of v4.35.0", "scripts/qualify-environments.sh",
     "LEAN4LEAN_V4_35_0_COMMIT v4.35.0-core\n", "", "test_qualify_environments"),
    ("the qualification ignores a failed attack", "scripts/qualify-environments.sh",
     '"${unsandboxed[@]/#/--skip=}" 2>&1 | live "$env" || return 1', '"${unsandboxed[@]/#/--skip=}" 2>&1 | live "$env" || true',
     "test_qualify_environments"),
    ("the qualification ignores an environment that failed", "scripts/qualify-environments.sh",
     'wait "${pids[$i]}" || failed+=("${all[$i]}")', 'wait "${pids[$i]}" || true', "test_qualify_environments"),
    ("the qualification skips an added environment", "scripts/qualify-environments.sh",
     "--diff-filter=AMRC", "--diff-filter=M", "test_qualify_environments"),
    ("the qualification skips a renamed environment", "scripts/qualify-environments.sh",
     "--diff-filter=AMRC", "--diff-filter=AM", "test_qualify_environments"),
    ("a change to the verifier runs no corpus in the environments that serve", "scripts/qualify-environments.sh",
     '      [[ " ${envs[*]-} " == *" $name "* ]] || corpus_only+=("$name")\n', "", "test_qualify_environments"),
    ("an added environment file runs the corpora of every other one", "scripts/qualify-environments.sh",
     'others="$VERIFY_PATHS"$\'\\n\'"!$dir/**"\n', 'others="$VERIFY_PATHS"\n', "test_qualify_environments"),
    ("the qualification ignores a change to the verifier in the newest environment", "scripts/qualify-environments.sh",
     '    [[ " ${envs[*]-} " == *" $env "* ]] || envs+=("$env")\n    while', "    while",
     "test_qualify_environments"),
    ("the qualification qualifies the oldest environment for a change to the verifier",
     "scripts/qualify-environments.sh", '    env="$(core | tail -n 1)"\n', '    env="$(core | head -n 1)"\n',
     "test_qualify_environments"),
    ("the qualification runs every corpus for a change to the Dockerfile's pins", "scripts/qualify-environments.sh",
     '  [[ "$(unpinned "$base")" != "$(unpinned "$head")" ]] || others+=',
     '  true || others+=', "test_qualify_environments"),
    ("the qualification ignores a Dockerfile change beyond its pins", "scripts/qualify-environments.sh",
     '  [[ "$(unpinned "$base")" != "$(unpinned "$head")" ]] || others+=',
     '  others+=', "test_qualify_environments"),
    ("the qualification replays the environments it runs the corpora alone in", "scripts/qualify-environments.sh",
     'for env in "${envs[@]}"; do\n  replay "$env"', 'for env in "${all[@]}"; do\n  replay "$env"',
     "test_qualify_environments"),
    ("the qualification runs the corpora without bubblewrap", "scripts/qualify-environments.sh",
     '  in_sandbox "${corpus[@]}" --entrypoint "/target/$attacks"',
     '  as_step "${corpus[@]}" --entrypoint "/target/$attacks"',
     "test_qualify_environments"),
    ("the qualification runs the corpora as root", "scripts/qualify-environments.sh",
     "  as_step --security-opt seccomp=unconfined",
     "  confined --user 0:0 --cap-add SYS_ADMIN --security-opt seccomp=unconfined",
     "test_qualify_environments"),
    ("the qualification does not show who runs a step", "scripts/qualify-environments.sh",
     '  "$work/identity.log" || fail "a corpus step does not run as user 65534 without capabilities"',
     '  "$work/identity.log" || true', "test_qualify_environments"),
    ("CI qualifies before AppArmor allows bubblewrap a user namespace", CI,
     "      - name: Allow bubblewrap a user namespace\n", "      - name: Let bubblewrap in\n",
     "test_qualify_environments"),
    ("the qualification runs the corpora when bubblewrap does not start", "scripts/qualify-environments.sh",
     '||\n  fail "bubblewrap does not start a sandbox in $ref"', '|| true', "test_qualify_environments"),
    ("the qualification passes when the unsandboxed attacks ran nothing", "scripts/qualify-environments.sh",
     '"$work/logs/$env.unsandboxed.log" || return 1', '"$work/logs/$env.unsandboxed.log" || true',
     "test_qualify_environments"),
    ("CI does not qualify new environments", CI,
     'run: scripts/qualify-environments.sh "ghcr.io/stubbi/qed-verify:$TAG" "$BASE_SHA" "$SHA"',
     'run: "true"', "test_qualify_environments"),
    ("the smoke test ignores a failed verification", "scripts/smoke-image.sh",
     '  [[ "$(cat "$spec/$1.status")" == 0 ]]\n', "  true\n", "test_smoke_image"),
    ("the smoke test starts every verification at once", "scripts/smoke-image.sh",
     "  while (($(jobs -rp | wc -l) >= parallel)); do wait -n || true; done\n", "", "test_smoke_image"),
    ("the smoke test runs one verification at a time", "scripts/smoke-image.sh",
     'parallel="${SMOKE_JOBS:-$(nproc)}"', 'parallel=1', "test_smoke_image"),
    ("the smoke test starts the slowest verification last", "scripts/smoke-image.sh",
     SMOKE_ORDER, SMOKE_ORDER.replace("project v4.33.1-core accepted\n", "").replace(
         "wait\n", "project v4.33.1-core accepted\nwait\n"), "test_smoke_image"),
    ("the smoke test starts the slowest verification second", "scripts/smoke-image.sh",
     SMOKE_ORDER, SMOKE_ORDER.replace("project v4.33.1-core accepted\nproject v4.33.1-core weaker\n",
                                      "project v4.33.1-core weaker\nproject v4.33.1-core accepted\n"),
     "test_smoke_image"),
    ("the smoke test accepts another bubblewrap", "scripts/smoke-image.sh",
     '--env "BUBBLEWRAP_VERSION=$bubblewrap"', '--env "BUBBLEWRAP_VERSION=0.9.0-1"', "test_smoke_image"),
    ("the smoke test checks no hash of a counted kernel", "deploy/verify/keyed-binaries.sha256",
     "43615eae60f63022296deb015a9c4d07f9f5d6d5bc64d147d7a14d78f08e90bb  /opt/lean4lean/v4.33.1/bin/qed-lean4lean\n",
     "", "test_smoke_image"),
    # The batch pod's bubblewrap
    ("the verifier image takes bubblewrap without its checksum", "deploy/verify/Dockerfile",
     ' && echo "${BUBBLEWRAP_SHA256}  bubblewrap_${BUBBLEWRAP_VERSION}_amd64.deb" | sha256sum -c - \\\n', "",
     "test_pipeline"),
    ("the verifier image builds its kernels with bubblewrap installed", "deploy/verify/Dockerfile",
     "      zstd=1.5.4+dfsg2-5 \\\n", "      zstd=1.5.4+dfsg2-5 bubblewrap=0.8.0-2+deb12u1 \\\n", "test_pipeline"),
    ("CI tests the batch sandbox with another bubblewrap", "scripts/install-ci-tools.sh",
     "BUBBLEWRAP_VERSION=0.8.0-2+deb12u1\n", "BUBBLEWRAP_VERSION=0.9.0-1\n", "test_pipeline"),
    ("the bubblewrap install changes any machine it runs on", "scripts/install-ci-tools.sh",
     '    [[ "${GITHUB_ACTIONS:-}" == true ]] || {', '    true || {', "test_pipeline"),
    ("the smoke test accepts a kernel the library replay is not keyed by", "scripts/smoke-image.sh",
     '  [[ "$actual" == "$line" ]] ||', '  true ||', "test_smoke_image"),
    ("CI lets the batch sandbox tests skip", CI,
     '          QED_REQUIRE_SANDBOX_TESTS: "1"\n', '          QED_REQUIRE_SANDBOX_TESTS: ""\n', "test_pipeline"),
    ("CI runs the batch sandbox tests as root", CI,
     "QED_BATCH_TEST_ROOT=/srv/qed-batch cargo test -p qed-verify --test batch --locked",
     "QED_BATCH_TEST_ROOT=/srv/qed-batch sudo -E cargo test -p qed-verify --test batch --locked", "test_pipeline"),
    ("CI runs the batch sandbox tests under a covered root", CI,
     "QED_BATCH_TEST_ROOT=/srv/qed-batch cargo test", "QED_BATCH_TEST_ROOT=/tmp/qed-batch cargo test",
     "test_pipeline"),
    ("the image runs as root", "deploy/worker/Dockerfile", "USER 65532:65532", "USER 0", "test_pipeline"),
    ("local builds use another compiler than CI", "rust-toolchain.toml",
     'channel = "1.100.1"', 'channel = "1.97.0"', "test_pipeline"),
    # Signatures
    ("the image is not signed", SIGN, 'cosign sign --yes "$ref"\n', "", "test_pipeline"),
    ("the signature is not checked against the image's commit", SIGN,
     '  --certificate-github-workflow-sha "$commit"\n', "", "test_pipeline"),
    ("the SBOM is not attested", SIGN, 'cosign attest --yes --type spdxjson --predicate "$sbom" "$ref"\n', "",
     "test_pipeline"),
    ("images are handed off unsigned", IMAGES, '            scripts/sign-image.sh "$image@$digest" "$SHA"\n', "",
     "test_pipeline"),
    ("the hand-off runs after a failed publish", IMAGES,
     "!contains(needs.*.result, 'failure') &&\n      !contains(needs.*.result, 'cancelled')",
     "true", "test_pipeline"),
    ("one image's hand-off sends what another image's job published", IMAGES,
     "WORKER_DIGESTS: ${{ needs.publish-worker.outputs.digests }}", "WORKER_DIGESTS: ${{ needs.publish-web.outputs.digests }}",
     "test_pipeline"),
    ("a release records success before its complete pin set is confirmed", IMAGES,
     " && needs.hand-off-release.outputs.confirmed == 'true'", "", "test_pipeline"),
    ("a publish job builds every image the release chose", IMAGES,
     '            [[ "$name" == "$IMAGE" ]] || continue\n', "", "test_pipeline"),
    ("a publish job builds an image the release did not choose", IMAGES,
     "contains(format(' {0} ', needs.release.outputs.images), ' verify ')", "true", "test_pipeline"),
    ("two images share one publish queue", IMAGES,
     "      group: images-publish-worker\n", "      group: images-publish-web\n", "test_pipeline"),
    ("the images of a release carry different tags", IMAGES,
     "          TAG: ${{ needs.release.outputs.tag }}\n          RELEASE_IMAGES",
     "          TAG: main-${{ github.run_id }}\n          RELEASE_IMAGES", "test_pipeline"),
    ("a release records success after an image failed", IMAGES,
     "STATE: ${{ !contains(needs.*.result, 'failure') && !contains(needs.*.result, 'cancelled') &&",
     "STATE: ${{ !contains(needs.*.result, 'cancelled') &&", "test_pipeline"),
    ("a release that chose no image records nothing", IMAGES,
     "(needs.release.outputs.images == '' ||\n", "(\n", "test_pipeline"),
    ("a release records nothing when the verifier alone published", IMAGES,
     "      (needs.publish-verify.outputs.digests != '' && needs.publish-verify.outputs.digests != '{}'))",
     "      false)", "test_pipeline"),
    # What CI tested
    ("the gate forgets a CI job", IMAGES, f"REQUIRED_JOBS: {REQUIRED}", f"REQUIRED_JOBS: {FEWER}", "test_pipeline"),
    ("the merge train forgets a CI job", TRAIN, f"REQUIRED_JOBS: {REQUIRED}", f"REQUIRED_JOBS: {FEWER}",
     "test_pipeline"),
    ("CI skips some pull requests", CI,
     "    types: [opened, reopened, synchronize]\n",
     "    types: [opened, reopened, synchronize]\n    paths: ['crates/**']\n", "test_pipeline"),
    ("CI reruns when an unchanged draft is marked ready", CI,
     "    types: [opened, reopened, synchronize]\n",
     "    types: [opened, reopened, synchronize, ready_for_review]\n", "test_pipeline"),
    ("the gate judges the commit CI ran on instead of the certificate's", IMAGES,
     "          SHA: ${{ github.sha }}\n          DEPLOY_WORKFLOW",
     "          SHA: ${{ github.event.workflow_run.head_sha || github.sha }}\n          DEPLOY_WORKFLOW", "test_pipeline"),
    ("the publish job skips the second gate", IMAGES,
     "      - name: Check again inside the concurrency group\n        id: gate\n",
     "      - name: Check again inside the concurrency group\n        id: gate\n        if: false\n", "test_pipeline"),
    ("the publish job builds on the first gate's word alone", IMAGES,
     "      - name: Build, push, smoke test, sign and attest the image\n        id: publish\n        if: steps.gate.outputs.publish == 'true'",
     "      - name: Build, push, smoke test, sign and attest the image\n        id: publish\n        if: needs.gate.outputs.publish == 'true'",
     "test_pipeline"),
    ("the gate publishes a commit no pull request merged", GATE,
     '[[ -n "$pr" ]] || fail', '[[ -n "$pr" ]] || publish true', "test_check_merged_pr"),
    ("the gate ignores the required jobs", GATE,
     'required_jobs_passed "$required_id" ||', 'true ||', "test_check_merged_pr"),
    ("the gate takes a failed tested job as proof of the tree", GATE,
     ".name == $name and .conclusion == \"success\"", ".name == $name", "test_check_merged_pr"),
    ("the gate takes any tested tree for this one", GATE,
     ".name == $name and", '(.name | startswith("tested ")) and', "test_check_merged_pr"),
    ("CI names a tree before every job passed", CI,
     "    needs: [tree, rust, pipeline, image]\n", "    needs: [tree]\n", "test_pipeline"),
    ("the gate publishes before CI on the release SHA finishes", GATE,
     'skip "$REQUIRED_WORKFLOW on ${SHA:0:7} has not finished."',
     "publish true", "test_check_merged_pr"),
    ("the gate publishes a commit that is not the tip", GATE,
     'if [[ "$SHA" != "$tip" ]]; then', "if false; then", "test_check_merged_pr"),
    ("the gate accepts a failed check", GATE,
     '((${#bad[@]} == 0)) || fail', "true || fail", "test_check_merged_pr"),
    ("the gate accepts red CI on the merge", GATE,
     '[[ "$conclusion" == success ]] ||', "true ||", "test_check_merged_pr"),
    ("the gate reruns CI whose own step failed", GATE,
     'def setup: IN("Set up job", "Initialize containers");', "def setup: true;", "test_check_merged_pr"),
    ("the gate reruns CI more than once", GATE,
     'if [[ "$attempt" == 1 && "${RERUN_SETUP_FAILURES:-}" == true ]]; then',
     'if [[ "${RERUN_SETUP_FAILURES:-}" == true ]]; then', "test_check_merged_pr"),
    ("the gate publishes CI that failed in set-up", GATE,
     '    publish false\n  fi\n  [[ "$attempt" != 1 ]]', '    publish true\n  fi\n  [[ "$attempt" != 1 ]]',
     "test_check_merged_pr"),
    ("the rerun starts Images after CI failed again", "scripts/rerun-ci.sh",
     '[[ "$conclusion" == success ]] ||\n  fail "CI on', 'true ||\n  fail "CI on', "test_rerun_ci"),
    ("the rerun reruns a later attempt", "scripts/rerun-ci.sh",
     'if [[ "$(field .run_attempt)" == 1 ]]; then', "if true; then", "test_rerun_ci"),
    ("the rerun starts Images twice", "scripts/rerun-ci.sh",
     'and .created_at >= \\"$ended\\" and', "and", "test_rerun_ci"),
    ("a publish job's second gate asks for a rerun", IMAGES,
     "      - name: Check again inside the concurrency group\n        id: gate\n        env:\n",
     '      - name: Check again inside the concurrency group\n        id: gate\n        env:\n          RERUN_SETUP_FAILURES: "true"\n',
     "test_pipeline"),
    # Images that limit anonymous pulls
    ("CI pulls Postgres from ECR Public", CI,
     "image: ghcr.io/stubbi/qed-mirror/postgres:", "image: public.ecr.aws/docker/library/postgres:", "test_mirror_images"),
    ("CI pulls Postgres without its token", CI, "          password: ${{ github.token }}\n", "", "test_mirror_images"),
    ("BuildKit comes from Docker Hub", "scripts/install-ci-tools.sh",
     "BUILDKIT_IMAGE=ghcr.io/stubbi/qed-mirror/moby/buildkit:", "BUILDKIT_IMAGE=moby/buildkit:", "test_mirror_images"),
    ("a base image comes from ECR Public", "deploy/verify/Dockerfile",
     "FROM ghcr.io/stubbi/qed-mirror/debian:", "FROM public.ecr.aws/docker/library/debian:", "test_mirror_images"),
    ("the Dockerfile frontend comes from Docker Hub", "deploy/web/Dockerfile",
     "# syntax=ghcr.io/stubbi/qed-mirror/docker/dockerfile:", "# syntax=docker/dockerfile:", "test_mirror_images"),
    ("a copy is pulled by its tag alone", "deploy/worker/Dockerfile",
     "cc-debian13:nonroot@sha256:29ee70762214fe8190cea04ef1c0a84a8365879e047ce8f911ae5a5ab2355fa2",
     "cc-debian13:nonroot", "test_mirror_images"),
    ("the mirror keeps a copy with another digest", "scripts/mirror-images.sh",
     '[[ "$(manifest_sha256 "$name@sha256:$sha")" == "$sha" ]] || fail "$name has no',
     'true || fail "$name has no', "test_mirror_images"),
    ("the mirror may write over a QED image", "scripts/mirror-images.sh",
     '[[ "$copy" =~ ^(ghcr\\.io/stubbi/qed-mirror/', '[[ "$copy" =~ ^(ghcr\\.io/stubbi/qed-[a-z]*/?', "test_mirror_images"),
    ("the merge train merges with a skipped job", "scripts/merge-train.sh",
     "    echo green\n  else\n    echo pending", "    echo green\n  else\n    echo green", "test_merge_train"),
    ("the merge train merges with a failed check", "scripts/merge-train.sh",
     '    completed/*) bad+=("$name") ;;\n', "", "test_merge_train"),
    # Production check
    ("the production check never fails", PRODUCTION, '  say "FAIL: $*"\n  exit 1', '  say "FAIL: $*"\n  exit 0',
     "test_check_production"),
    ("the production check waits forever", PRODUCTION, "if ((age < LAG_MINUTES)); then", "if true; then",
     "test_check_production"),
    ("the production check passes ready jobs that no run takes", PRODUCTION,
     "and ($last == null or $now - $last > 7200))", "and false)", "test_check_production"),
    ("the production check fails a burst after an idle queue", PRODUCTION,
     "$oldest != null and $now - ($oldest | at) > 7200", "true", "test_check_production"),
    ("the production check counts jobs of a parked class as ready", PRODUCTION,
     "select(.cost_class | IN($parked[]) | not)", "select(true)", "test_check_production"),
    ("the production check passes a status that does not answer", PRODUCTION,
     '  found "$SITE/api/v1/status does not answer.', '  true "$SITE/api/v1/status does not answer.',
     "test_check_production"),
    ("a stall hides a release that did not arrive", PRODUCTION,
     '  problems+=("$*")', '  problem "$*"', "test_check_production"),
]


def copy():
    scratch = Path(tempfile.mkdtemp(prefix="qed-mutate-"))
    for part in (".github", "scripts", "deploy"):
        shutil.copytree(ROOT / part, scratch / part, ignore=shutil.ignore_patterns("__pycache__"))
    shutil.copy(ROOT / "rust-toolchain.toml", scratch / "rust-toolchain.toml")
    shutil.copytree(ROOT / "docs" / "decisions", scratch / "docs" / "decisions")
    for crate in ("qed-core", "qed-source", "qed-verify"):
        (scratch / "crates" / crate).mkdir(parents=True)
        shutil.copy(ROOT / "crates" / crate / "Cargo.toml", scratch / "crates" / crate / "Cargo.toml")
    # Which qed-core modules the verifier builds without.
    shutil.copytree(ROOT / "crates" / "qed-core" / "src", scratch / "crates" / "qed-core" / "src")
    # The verify image's smoke test reads these.
    fixtures = Path("crates/qed-verify/tests/fixtures")
    for name in ("good", "projects"):
        shutil.copytree(ROOT / fixtures / name, scratch / fixtures / name)
    return scratch


def fails(scratch, module, *, show_failure=False):
    result = subprocess.run(
        [sys.executable, "-m", "unittest", "--failfast", module],
        cwd=scratch / "scripts" / "tests",
        capture_output=True,
        text=True,
    )
    if result.returncode != 0 and show_failure:
        print(result.stdout, end="")
        print(result.stderr, end="", file=sys.stderr)
    return result.returncode != 0


def main():
    scratch = copy()
    try:
        modules = sorted({m[-1] for m in MUTATIONS})
        broken = [m for m in modules if fails(scratch, m, show_failure=True)]
        if broken:
            print(f"FAIL: the unchanged copy fails {', '.join(broken)}")
            return 1
    finally:
        shutil.rmtree(scratch)
    missed = 0
    for what, file, text, replacement, module in MUTATIONS:
        scratch = copy()
        try:
            path = scratch / file
            content = path.read_text()
            if text not in content:
                print(f"FAIL: {what}: '{text.strip()[:60]}' is not in {file}; update the mutation")
                missed += 1
                continue
            path.write_text(content.replace(text, replacement, 1))
            if fails(scratch, module):
                print(f"caught: {what} ({module})")
            else:
                print(f"MISSED: {what}: {module} still passes")
                missed += 1
        finally:
            shutil.rmtree(scratch)
    print(f"{len(MUTATIONS) - missed} of {len(MUTATIONS)} mutations caught")
    return 1 if missed else 0


if __name__ == "__main__":
    sys.exit(main())
