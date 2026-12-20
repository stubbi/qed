"""deploy/lean/export-input/export-verdicts.sh gives every export input of a counted kernel the cases
of same-verdicts.sh that can be written as a kernel input, and the attack corpus of ADR 0056,
decision 5, and the image build stops when one judges a case otherwise.

Stand-ins answer like the programs. `lean -o` writes `compiled` to its output and `lean --run
Forge.lean` writes `forged` to its output. The stand-in dump writes a kernel input that names its
arguments and holds every spelling the script edits. The agreeing export input judges each case as
the real ones do: it fails a case whose modules are forged, naming the constant, refuses a name
the environment holds with the kernel's error, and refuses an edited or unreadable input. Its
variants each get one class of case wrong. The script must pass the agreeing stand-in, run every
case it names, and fail every variant. Other tests check that the image build runs it, and that
the export input keeps the guards of rules 1, 3 and 4.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from support import ROOT

HERE = ROOT / "deploy/lean/export-input"
SCRIPT = HERE / "export-verdicts.sh"

FAKE_LEAN = """#!/bin/sh
if [ "$1" = --run ]; then printf 'forged\\n' > "$5"; exit 0; fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; printf 'compiled\\n' > "$1"; fi
  shift
done
"""

# A kernel input that names the dump's arguments, with one line of each spelling the script edits.
FAKE_DUMP = r"""#!/bin/sh
cat <<EOF
{"format":"qed.kernel-input/v1","imports":[["Init"]],"units":1}
{"copies":[],"form":"qed.canonical-export/v1","kind":"submission","lines":9}
{"meta":{"lean":{"githash":"abc0","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"QedC1"}}
{"bvar":0,"ie":0}
{"const":{"name":1,"us":[]},"ie":1}
{"ie":2,"letE":{"nondep":false}}
{"ie":3,"natVal":"12345678901234567890123"}
{"ie":4,"strVal":"\u0009"}
{"thm":{"name":1}}
{"copies":[],"form":"qed.canonical-export/v1","kind":"submission","lines":1}
{"case":"$*"}
EOF
"""

# @HOOK@ runs after the input is read, with $case, $forged, $library and $args set.
KERNEL = r"""#!/bin/sh
if [ "${1:-}" = --rewrite ]; then
  @REWRITE@
  exit 0
fi
@READY@
input=$(cat)
args="$*"
case "$LEAN_PATH" in */lib-s:*) library=lib-s ;; */lib-e:*) library=lib-e ;; *) library=lib ;; esac
case=$(printf '%s\n' "$input" | sed -n 's/^{"case":"\(.*\)"}$/\1/p')
# One unit for each entry: the same verdicts as one unit for the submission.
case "$case" in *" --split") case=${case% --split} ;; esac
forged=no
for m in $case; do
  for dir in $(printf '%s' "$LEAN_PATH" | tr : ' '); do
    [ -e "$dir/$m.olean" ] && grep -q forged "$dir/$m.olean" && forged=yes
  done
done
fail() { echo "qed-stand-in-export found a problem in unit 1: $1" >&2; exit 40; }
refuse() { echo "qed-stand-in-export found a problem in unit 1:" >&2; echo "while adding declaration '$1': (kernel) constant has already been declared '$1'" >&2; exit 40; }
malformed() { echo "the input is malformed" >&2; exit 41; }
has() { printf '%s\n' "$input" | grep -qF -- "$1"; }
@HOOK@
has QedNowhere && { echo "could not load the input's imports: QedNowhere" >&2; exit 43; }
has '"kind":"entries"' && malformed
[ "$case" = QedP0 ] && malformed
[ "$case" = "QedC2 QedC1 --leave-out QedC1.n" ] && fail "QedC1.t uses QedC1.n, which the environment does not hold"
has '{"axiom":{' && malformed
has '"mdata"' && malformed
has '"githash":"0000' && malformed
has '"units":2' && malformed
has '"kind":"submission"' || malformed
has '{ "name":' && fail "line 6 reads back otherwise"
has '"nondep":true' && fail "line 7 reads back otherwise"
has '"natVal":"0' && fail "line 8 reads back otherwise"
has '"strVal":"\t"' && fail "line 9 reads back otherwise"
has 'Qed\u0043' && fail "line 4 reads back otherwise"
has '"copies":[0]' && fail "the submission marks a copy"
[ "$args" = "--pool QedD1" ] && malformed
case "$case" in
  QedTree) malformed ;;
  *"--forge-rec "*) fail "${case##*--forge-rec }" ;;
  *"--forge-ctor "*) fail "${case##*--forge-ctor }" ;;
esac
[ "$library" = lib-s ] && [ "$case" = QedLibX ] && fail QedLibX.x
if [ "$forged" = yes ]; then
  case "$case" in
    QedBad) fail QedBad.t ;;
    QedT1) fail QedTwice.same ;;
    QedO1) fail QedO1.w ;;
    QedR) echo "could not finalize the import: environment already contains 'QedDup.x' from QedX" >&2; exit 43 ;;
    "QedR QedX QedY") refuse QedDup.x ;;
    QedDupT | "QedDupT QedT2" | "QedOnT2 QedDupT --copy QedTwice.same") refuse QedTwice.same ;;
    QedDupS) refuse QedSorry.t ;;
    QedDupA) refuse QedAx.t ;;
    QedDupI) refuse QedTwice.same ;;
  esac
fi
echo "checked 1 declarations"
"""


def kernel(hook: str = "", ready: str = "echo ready", rewrite: str = "cat") -> str:
    return KERNEL.replace("@HOOK@", hook or ":").replace("@READY@", ready).replace("@REWRITE@", rewrite)


AGREEING = kernel()
# Reads every edited or unreadable input as a rejection, exit 40, where the kernels exit 41.
MALFORMED_AS_REJECTED = kernel(hook="malformed() { echo malformed >&2; exit 40; }")
# Passes everything.
PASSES_EVERYTHING = kernel(hook='echo "checked 1 declarations"; exit 0')
# Passes a recursor line that differs from the one the kernel generates (rule 3).
PASSES_A_FORGED_RECURSOR = kernel(
    hook='case "$case" in *--forge-rec*) echo "checked 1 declarations"; exit 0 ;; esac'
)
# Passes a constructor line that differs from the one the kernel generates, as an entry.
PASSES_A_FORGED_ENTRY_CONSTRUCTOR = kernel(
    hook='case "$case" in "QedOnIndB QedIndB --forge-ctor QedB.a") echo "checked 1 declarations"; exit 0 ;; esac'
)
# Passes a name its closure does not reach.
PASSES_OUTSIDE_THE_CLOSURE = kernel(hook='[ "$case" = QedO1 ] && { echo "checked 1 declarations"; exit 0; }')
# Passes a theorem by rfl in an image where it does not hold.
PASSES_ACROSS_AN_IMAGE_CHANGE = kernel(
    hook='[ "$library" = lib-s ] && [ "$case" = QedLibX ] && { echo "checked 1 declarations"; exit 0; }'
)
# Adds a theorem under a name the environment holds (rule 4).
ADDS_A_NAME_THE_ENVIRONMENT_HOLDS = kernel(
    hook='[ "$case" = QedDupI ] && { echo "checked 1 declarations"; exit 0; }'
)
# Refuses the entry marked as a copy of a library theorem.
REFUSES_A_COPY = kernel(hook='[ "$case" = "QedOnT2 QedDupI --copy QedTwice.same" ] && refuse QedTwice.same')
# Refuses a name the environment holds without the kernel's error.
REFUSES_WITHOUT_THE_KERNELS_ERROR = kernel(hook='refuse() { echo "qed-stand-in-export found a problem in unit 1: refused $1" >&2; exit 40; }')
# Fails naming the constant, without the export input's report.
FAILS_WITHOUT_A_REPORT = kernel(hook='fail() { echo "$1" >&2; exit 40; }')
# Fails without naming the constant.
FAILS_WITHOUT_A_NAME = kernel(hook='fail() { echo "qed-stand-in-export found a problem in unit 1: failed" >&2; exit 40; }')
# Accepts an unsafe declaration.
ACCEPTS_UNSAFE = kernel(hook='[ "$case" = QedTree ] && { echo "checked 1 declarations"; exit 0; }')
# Passes a non-canonical spelling (rule 1).
PASSES_ANOTHER_SPELLING = kernel(hook="""has() { case "$1" in '"natVal":"0') return 1 ;; esac; printf '%s\\n' "$input" | grep -qF -- "$1"; }""")
# Accepts a pool's slot for another closure.
ACCEPTS_ANOTHER_POOL = kernel(hook='[ "$args" = "--pool QedD1" ] && { echo "checked 1 declarations"; exit 0; }')
# Prints nothing before it reads its input.
NOT_READY = kernel(ready=":")
# Writes an input back otherwise.
REWRITES_OTHERWISE = kernel(rewrite="cat; echo extra")
# Ends with an exception nothing catches, exit 1, where it cannot load an import: a fault taken
# for a verdict.
UNCAUGHT_ON_A_FAULT = kernel(hook="has QedNowhere && { echo 'uncaught exception: no such file' >&2; exit 1; }")
# Reports a fault as a problem with the input.
REJECTS_ON_A_FAULT = kernel(hook="has QedNowhere && fail 'no such file'")
# Accepts an input whose closure lacks Init.Prelude.
ACCEPTS_AN_EMPTY_CLOSURE = kernel(hook='[ "$case" = QedP0 ] && { echo "checked 1 declarations"; exit 0; }')
# Reads an entries unit after a submission unit.
READS_ENTRIES_AFTER_THE_SUBMISSION = kernel(
    hook='has \'"kind":"entries"\' && has \'"kind":"submission"\' && { echo "checked 1 declarations"; exit 0; }'
)
# Adds an entry that uses a constant the environment does not hold, and fails only later.
ADDS_AN_ENTRY_THAT_USES_WHAT_IS_MISSING = kernel(
    hook='[ "$case" = "QedC2 QedC1 --leave-out QedC1.n" ] && fail "unknown constant QedC1.n"'
)
# Refuses a submission given as one unit for each entry.
REFUSES_A_SPLIT_SUBMISSION = kernel(hook="has ' --split\"' && malformed")
# Counts nothing.
SILENT = kernel(hook='echo() { [ "$1" = ready ] && printf "ready\\n"; :; }')

# The export inputs exit with another code on a case they both fail, where the script needs them
# to agree; on a `rejected` case they may differ (40 or 41).
EXITS_ONE_ON_A_FAILURE = kernel(hook='fail() { echo "qed-stand-in-export found a problem in unit 1: $1" >&2; exit 1; }')
EXITS_MALFORMED_ON_A_REJECTION = kernel(hook='has \'"natVal":"0\' && { echo "unreadable" >&2; exit 41; }')


def run(*kernels: str) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        bin_dir = Path(tmp)
        names = []
        for name, text in [("lean", FAKE_LEAN), ("dump", FAKE_DUMP)] + [
            (f"kernel{i}", k) for i, k in enumerate(kernels)
        ]:
            path = bin_dir / name
            path.write_text(text)
            path.chmod(0o755)
            names.append(str(path))
        env = dict(os.environ, PATH=f"{bin_dir}:/usr/bin:/bin")
        return subprocess.run(
            ["sh", str(SCRIPT), *names[1:]],
            env=env,
            capture_output=True,
            text=True,
            timeout=300,
        )


def ran(result: subprocess.CompletedProcess) -> list:
    return [line for line in result.stdout.splitlines() if line.startswith("export-verdicts: ")]


class ExportVerdicts(unittest.TestCase):
    def test_export_inputs_that_agree_pass_every_case(self):
        result = run(AGREEING, AGREEING)
        self.assertEqual(result.returncode, 0, result.stderr)
        lines = ran(result)
        checks = sum(1 for line in SCRIPT.read_text().splitlines() if line.startswith("check "))
        self.assertEqual(len(lines), checks)
        for case in [
            "QedIndB --forge-rec QedB.rec in lib: fails",
            "QedIndB --forge-ctor QedB.a in lib: fails",
            "QedOnIndB QedIndB --forge-rec QedB.rec in lib: fails",
            "QedOnIndB QedIndB --forge-ctor QedB.a in lib: fails",
            "QedO1 in lib: fails",
            "QedLibX in lib-e: ok",
            "QedLibX in lib-s: fails",
            "QedTree in lib: malformed",
            "QedDupI in lib: refused",
            "QedOnT2 QedDupI --copy QedTwice.same in lib: ok",
            "QedD3 [--pool QedD1 QedD2] in lib: ok",
            "QedD3 [--pool QedD1] in lib: malformed",
            "QedD3 [--generic QedD1 QedD2 QedU3] in lib: ok",
            "QedP0 in lib: malformed",
            "QedC6 QedC1 QedC2 QedC3 QedC4 QedC5 --split in lib: ok",
            "QedC2 QedC1 --leave-out QedC1.n in lib: fails",
        ]:
            self.assertIn(f"export-verdicts: {case}", lines)
        self.assertTrue(any(line.startswith("export-verdicts: QedC1 [1s/") and line.endswith("in lib: crashed") for line in lines))
        self.assertTrue(any(line.startswith("export-verdicts: QedForms --split [/") and line.endswith("in lib: malformed") for line in lines))

    def test_one_that_judges_a_case_otherwise_stops_it(self):
        for name, variant in [
            ("malformed as rejected", MALFORMED_AS_REJECTED),
            ("passes everything", PASSES_EVERYTHING),
            ("a forged recursor", PASSES_A_FORGED_RECURSOR),
            ("a forged constructor of an entry", PASSES_A_FORGED_ENTRY_CONSTRUCTOR),
            ("outside the closure", PASSES_OUTSIDE_THE_CLOSURE),
            ("across an image change", PASSES_ACROSS_AN_IMAGE_CHANGE),
            ("a name the environment holds", ADDS_A_NAME_THE_ENVIRONMENT_HOLDS),
            ("refuses a copy", REFUSES_A_COPY),
            ("without the kernel's error", REFUSES_WITHOUT_THE_KERNELS_ERROR),
            ("without a name", FAILS_WITHOUT_A_NAME),
            ("without a report", FAILS_WITHOUT_A_REPORT),
            ("unsafe", ACCEPTS_UNSAFE),
            ("another spelling", PASSES_ANOTHER_SPELLING),
            ("another pool", ACCEPTS_ANOTHER_POOL),
            ("not ready", NOT_READY),
            ("rewrites otherwise", REWRITES_OTHERWISE),
            ("silent", SILENT),
            ("an uncaught exception on a fault", UNCAUGHT_ON_A_FAULT),
            ("a fault reported as a problem", REJECTS_ON_A_FAULT),
            ("a closure without Init.Prelude", ACCEPTS_AN_EMPTY_CLOSURE),
            ("entries after the submission", READS_ENTRIES_AFTER_THE_SUBMISSION),
            ("an entry that uses what is missing", ADDS_AN_ENTRY_THAT_USES_WHAT_IS_MISSING),
            ("a submission of one unit for each entry", REFUSES_A_SPLIT_SUBMISSION),
        ]:
            with self.subTest(name):
                self.assertNotEqual(run(AGREEING, variant).returncode, 0, name)

    def test_export_inputs_that_agree_on_a_wrong_exit_code_stop_it(self):
        # The exit code of a failure and of a malformed input is checked on its own, not only
        # against the other export input's.
        for name, variant in [
            ("exit 1 on a failure", EXITS_ONE_ON_A_FAILURE),
            ("an uncaught exception on a fault", UNCAUGHT_ON_A_FAULT),
            ("malformed as rejected", MALFORMED_AS_REJECTED),
        ]:
            with self.subTest(name):
                self.assertNotEqual(run(variant, variant).returncode, 0, name)

    def test_export_inputs_may_differ_only_on_a_rejection(self):
        self.assertNotEqual(run(AGREEING, EXITS_ONE_ON_A_FAILURE).returncode, 0)
        result = run(AGREEING, EXITS_MALFORMED_ON_A_REJECTION)
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
