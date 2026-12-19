# Comparing bound ordinary import views

Status: held prerequisite for the private verified-dependency trial. The
comparator is pure Rust. It has no verifier or worker caller in this change.

The inputs are the actual full fresh import observation of one base and
the actual isolated per-module observation of a target, already bound to
the worker's independently read files with `import_observation::bind_with`.
The caller also supplies the expected observer. A solution needs the
separate isolated observation of its fresh challenge target. Its challenge
must itself have an exact covered import view. Kernel exits, attestation,
tool and image identities, trial intent, and declaration and axiom evidence
remain separate obligations.

The comparison allows only exact Toolchain and Dependency role rows from
the base. The run-local root index can change when an immutable dependency
root is relocated. The role, relative module-part slot, part kind, length and
SHA-256 cannot change. Each omitted imported module's actual effective flags,
ordered declared imports (including repeated edges), loaded region groups,
applicable selection-candidate sets and ordered run declaration inventory
must match its base row. Relative order of the covered closure must remain
the same. Unused rows in the base do not transfer their coverage to other
modules. A prior Solution or Synthetic role never supplies covered imports.
A dependency calibration target also needs its own ordinary target part,
ordered declarations and direct imports to match the base row.

For the separate independent kernel's per-module finalizer, the IR and
server selection fields are null. The comparator checks its actual pinned
main selection and the exact loaded IR regions without inferring either
non-applicable selection. It does not identify a unique part where several
region-root objects share one selection.

A new challenge is not a covered module. Its separately measured target
part, ordered declarations and direct imports must match the ordinary
challenge row if it appears in the solution's observation. A solution that
does not import the separately measured challenge is also supported. Other fresh imported modules,
unexpected roles, or a meta or IR-transitive effective challenge view
refuse this initial pilot. A solution target can have the same name as the
prior base solution, but no coverage comes from that prior solution.

This comparison checks observed input views. It does not prove identical
kernel environments, replay completeness, an axiom or kernel verdict,
signed-log authority or permission to omit verification.

## Native benign fixture

Build the two pinned observers from the verifier sources first. Set
`LEAN_ROOT`, `LEAN_OBSERVER` and `LEAN4LEAN_OBSERVER` to the exact native
distribution and observer binaries. From the repository root, generate
the fixture in a new temporary directory:

```sh
set -eu
L=$(cd "$LEAN_ROOT" && pwd -P)
T=$(mktemp -d)
T=$(cd "$T" && pwd -P)
export LEAN_SYSROOT="$L" LEAN_ABORT_ON_PANIC=1 PATH="$L/bin:/usr/bin:/bin"
test "$(lean --githash)" = 819816b2e0a3bf405af45ae5c7af2491d8f5bee6
mkdir "$T/base-dependency" "$T/base-solution" "$T/base-root" \
      "$T/trial-dependency" "$T/trial-challenge" "$T/trial-solution"
printf 'import Init\nprivate theorem hidden : True := trivial\ntheorem a : True := hidden\n' >"$T/base-dependency/A.lean"
printf 'import A\nimport A\ntheorem b : True := a\n' >"$T/base-dependency/B.lean"
printf 'import B\ntheorem old_solution : True := b\n' >"$T/base-solution/Old.lean"
printf 'import B\ntheorem c : True := b\n' >"$T/trial-challenge/C.lean"
printf 'import C\nimport B\ntheorem s : True := c\n' >"$T/trial-solution/QedSubmission.lean"
(cd "$T/base-dependency" && LEAN_PATH="$L/lib/lean:$T/base-dependency" lean -o A.olean A.lean &&
 LEAN_PATH="$L/lib/lean:$T/base-dependency" lean -o B.olean B.lean)
(cd "$T/base-solution" && LEAN_PATH="$L/lib/lean:$T/base-dependency" lean -o Old.olean Old.lean)
LEAN_PATH="$L/lib/lean:$T/base-dependency:$T/base-solution" lean --run \
  deploy/lean/qed-export/QedModcheck.lean --root "$T/base-root/QedRoot.olean" A B Old
cp "$T/base-dependency/"*.olean "$T/trial-dependency/"
(cd "$T/trial-challenge" && LEAN_PATH="$T/trial-dependency:$L/lib/lean" lean -o C.olean C.lean)
(cd "$T/trial-solution" && LEAN_PATH="$T/trial-dependency:$L/lib/lean:$T/trial-challenge" \
 lean -o QedSubmission.olean QedSubmission.lean)
for observer in lean lean4lean; do
  case "$observer" in
    lean) binary="$LEAN_OBSERVER" ;;
    lean4lean) binary="$LEAN4LEAN_OBSERVER" ;;
  esac
  basepath="$L/lib/lean:$T/base-dependency:$T/base-solution:$T/base-root"
  trialpath="$T/trial-dependency:$L/lib/lean:$T/trial-challenge:$T/trial-solution"
  LEAN_PATH="$basepath" "$binary" --fresh QedRoot --root "$L/lib/lean" \
    --root "$T/base-dependency" --root "$T/base-solution" --root "$T/base-root" >"$T/$observer-base.json"
  LEAN_PATH="$basepath" "$binary" --module B --root "$L/lib/lean" \
    --root "$T/base-dependency" --root "$T/base-solution" --root "$T/base-root" >"$T/$observer-calibration.json"
  for target in C QedSubmission; do
    LEAN_PATH="$trialpath" "$binary" --module "$target" --root "$T/trial-dependency" \
      --root "$L/lib/lean" --root "$T/trial-challenge" --root "$T/trial-solution" >"$T/$observer-$target.json"
  done
done
QED_IMPORT_COVERAGE_SAMPLE="$T" cargo test -p qed-verify --lib \
  actual_native_views_cover_calibration_challenge_and_submission -- --ignored
```

The ignored test binds and hashes all actual report parts before comparing
the three cases for each observer. It is an ordinary trusted native input
test. It is not hosted sandbox qualification, checker equivalence or a
production speed measurement.
