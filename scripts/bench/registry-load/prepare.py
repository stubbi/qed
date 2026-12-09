#!/usr/bin/env python3
"""Prepare bounded, offline QED workload plans and preflight fixed Lean sources locally."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from uuid import UUID, uuid4, uuid5

TOOLCHAIN = 'leanprover/lean4:v4.36.0'
LEAN_COMMIT = '611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9'
ENVIRONMENT = 'v4.36.0-core'
LEVELS = (1, 2, 4)
MAX_JOBS = 24
CASES = (
    ('arithmetic', 'Nat addition is associative.', '''theorem add_assoc (a b c : Nat) : (a + b) + c = a + (b + c) :=
  Nat.add_assoc a b c'''),
    ('logic', 'Conjunction is commutative.', '''theorem swap (p q : Prop) : p ∧ q → q ∧ p :=
  fun h => And.intro h.right h.left'''),
    ('inductive', 'Mirroring a binary tree twice returns the original.', '''inductive Tree where
  | leaf : Nat → Tree
  | node : Tree → Tree → Tree

def mirror : Tree → Tree
  | .leaf n => .leaf n
  | .node l r => .node (mirror r) (mirror l)

theorem mirror_twice (t : Tree) : mirror (mirror t) = t := by
  induction t with
  | leaf n => rfl
  | node l r hl hr => simp [mirror, hl, hr]'''),
    ('list', 'Appending an empty list preserves the input.', '''theorem append_nil_self (xs : List Nat) : xs ++ [] = xs := by
  induction xs with
  | nil => rfl
  | cons x xs ih => simp [List.cons_append, ih]'''),
    ('data', 'Translating a record by zero preserves its fields.', '''structure Point where
  x : Nat
  y : Nat

def shift (p : Point) (n : Nat) : Point := { x := p.x + n, y := p.y + n }

theorem shift_zero (p : Point) : shift p 0 = p := by
  cases p
  simp [shift]'''),
    ('algorithm', 'A recursive list sum distributes over concatenation.', '''def total : List Nat → Nat
  | [] => 0
  | x :: xs => x + total xs

theorem total_append (xs ys : List Nat) : total (xs ++ ys) = total xs + total ys := by
  induction xs with
  | nil => simp [total]
  | cons x xs ih => simp [total, List.cons_append, ih, Nat.add_assoc]'''),
    ('type-error', 'Ordinary type mismatch: a Boolean is not a natural number.',
     'def ordinaryTypeError : Nat := true'),
)


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':')).encode('utf-8')


def revision(lean):
    # qed-source::Source::digest uses serde_json::to_vec in this field order,
    # not alphabetically sorted keys. The exact UTF-8 source and final LF matter.
    source = {'schema': 'qed.source/v1', 'toolchain': TOOLCHAIN, 'lean': lean, 'citation': None}
    return {'revision': hashlib.sha256(compact(source)).hexdigest(), 'source': source}


def build_plan(plan_id):
    batches = {}
    waves = []
    for clients in LEVELS:
        jobs = []
        for key, description, body in CASES:
            namespace = f'QedLoad_{plan_id.hex}_w{clients}_{key.replace("-", "_")}'
            rev = revision(f'namespace {namespace}\n\n{body}\n\nend {namespace}\n')
            item = {'key': key, 'environment': ENVIRONMENT, 'input': {'kind': 'source', 'revision': rev}}
            case = {'key': key, 'description': description, 'revision': rev['revision'],
                    'expected_native': 'reject' if key == 'type-error' else 'pass',
                    'treatment': 'fresh'}
            jobs.append((item, case))
        original = jobs[0][0]
        duplicate = {'key': 'duplicate', 'environment': ENVIRONMENT, 'input': original['input']}
        jobs.append((duplicate, {'key': 'duplicate', 'description': 'Byte-identical source revision of arithmetic in this wave.',
                                 'revision': original['input']['revision']['revision'], 'expected_native': 'pass',
                                 'treatment': 'exact_duplicate', 'duplicate_of': 'arithmetic'}))
        groups = []
        if len(jobs) % clients != 0:
            raise RuntimeError('workload must divide evenly across simulated clients')
        width = len(jobs) // clients
        for index in range(clients):
            name = f'client-{index + 1:02d}'
            path = f'wave-{clients}/{name}.batch.json'
            request_id = str(uuid5(plan_id, f'wave-{clients}/{name}'))
            subset = jobs[index * width:(index + 1) * width]
            batches[path] = {'schema': 'qed.verification-batch/v1', 'request_id': request_id,
                             'items': [item for item, _ in subset]}
            groups.append({'client': name, 'file': path, 'request_id': request_id,
                           'cases': [case for _, case in subset]})
        waves.append({'clients': clients, 'jobs': len(jobs), 'batches': groups})
    total = sum(wave['jobs'] for wave in waves)
    if total > MAX_JOBS:
        raise RuntimeError('workload exceeds its immutable item bound')
    manifest = {'schema': 'qed.registry-load-plan/v1', 'plan_id': str(plan_id), 'toolchain': TOOLCHAIN,
                'environment': ENVIRONMENT, 'total_jobs': total, 'max_jobs': MAX_JOBS, 'waves': waves,
                'held_cases': [
                    {'key': 'public-package', 'scheduled': False, 'repository': 'https://github.com/leanprover-community/batteries',
                     'commit': 'b4b25a3886a16daacaf6615c2eea7170a6e8f458', 'toolchain': TOOLCHAIN,
                     'requires': 'Review exact source pin, package graph, profile and available budget before a project verification.'},
                    {'key': 'advanced-mathematics', 'scheduled': False,
                     'requires': 'Qualify exact source revisions, toolchain and dependencies for advanced mathematics, then define a separate matched cohort.'},
                ]}
    return manifest, batches


def write_json(path, value):
    with path.open('x', encoding='utf-8') as file:
        json.dump(value, file, ensure_ascii=False, indent=2)
        file.write('\n')


def write_plan(out, plan_id):
    # The caller names a new directory. Never overwrite or follow an existing
    # output directory, even if it is an empty directory or a symlink.
    out = out.absolute()
    out.mkdir(mode=0o700)
    out = out.resolve(strict=True)
    manifest, batches = build_plan(plan_id)
    for wave in manifest['waves']:
        (out / f'wave-{wave["clients"]}').mkdir()
    for name, batch in batches.items():
        write_json(out / name, batch)
    write_json(out / 'plan.json', manifest)
    return out


def local_environment(out, executable):
    home = out / 'home'
    temp = out / 'tmp'
    home.mkdir(mode=0o700, exist_ok=True)
    temp.mkdir(mode=0o700, exist_ok=True)
    return {'PATH': str(executable.parent) + os.pathsep + os.defpath, 'HOME': str(home),
            'TMPDIR': str(temp), 'LC_ALL': 'C', 'PYTHONDONTWRITEBYTECODE': '1'}


def sandbox_command(out, command):
    # This is a native research guard, not the production gVisor verifier. The
    # local preflight has no correctness claim if its OS guard is unavailable.
    if sys.platform != 'darwin' or not Path('/usr/bin/sandbox-exec').is_file():
        raise RuntimeError('native preflight requires the macOS network/write sandbox')
    policy = '''(version 1)
(allow default)
(deny network*)
(deny file-write*)
(allow file-write* (subpath (param "QED_LOAD_OUT")))'''
    return ['/usr/bin/sandbox-exec', '-D', f'QED_LOAD_OUT={out}', '-p', policy, *map(str, command)]


def preflight(out, plan_id, lean):
    out = out.resolve(strict=True)
    lean = lean.resolve(strict=True)
    manifest, batches = build_plan(plan_id)
    if json.loads((out / 'plan.json').read_text(encoding='utf-8')) != manifest or any(
            json.loads((out / name).read_text(encoding='utf-8')) != batch for name, batch in batches.items()):
        raise RuntimeError('the output plan differs from the fixed source workload')
    native = out / 'native'
    native.mkdir(mode=0o700)
    env = local_environment(native, lean)

    def invoke(args, cwd):
        start = time.monotonic()
        result = subprocess.run(sandbox_command(native, [lean, *args]), cwd=cwd, env=env,
                                capture_output=True, text=True, timeout=30)
        return result, round((time.monotonic() - start) * 1000, 3)

    version, _ = invoke(['--version'], native)
    commit, _ = invoke(['--githash'], native)
    if version.returncode or commit.returncode or 'version 4.36.0,' not in version.stdout or commit.stdout.strip() != LEAN_COMMIT:
        raise RuntimeError('preflight requires the exact Lean 4.36.0 release')
    report = {'schema': 'qed.registry-load-native-preflight/v1', 'plan_id': str(plan_id), 'toolchain': TOOLCHAIN,
              'compiler_version': version.stdout.strip(), 'compiler_commit': commit.stdout.strip(),
              'compiler_sha256': hashlib.sha256(lean.read_bytes()).hexdigest(), 'results': []}
    seen = set()
    for wave in manifest['waves']:
        for group in wave['batches']:
            for case, item in zip(group['cases'], batches[group['file']]['items']):
                rev = item['input']['revision']
                digest = rev['revision']
                if digest in seen:
                    continue
                seen.add(digest)
                directory = native / digest
                directory.mkdir()
                (directory / 'Proof.lean').write_bytes(rev['source']['lean'].encode('utf-8'))
                result, elapsed = invoke(['-o', 'Proof.olean', 'Proof.lean'], directory)
                diagnostic = result.stdout + result.stderr
                (directory / 'compiler.log').write_text(diagnostic, encoding='utf-8')
                compiled = directory / 'Proof.olean'
                if case['expected_native'] == 'pass':
                    if result.returncode != 0 or not compiled.is_file():
                        raise RuntimeError(f'expected a compiled proof for {case["key"]}: {diagnostic}')
                    outcome = 'pass'
                else:
                    if result.returncode <= 0 or compiled.exists() or 'type mismatch' not in diagnostic.lower():
                        raise RuntimeError(f'expected an ordinary type mismatch for {case["key"]}: {diagnostic}')
                    outcome = 'reject'
                report['results'].append({'revision': digest, 'wave_clients': wave['clients'], 'case': case['key'],
                                          'outcome': outcome, 'returncode': result.returncode, 'elapsed_ms': elapsed,
                                          'olean_sha256': hashlib.sha256(compiled.read_bytes()).hexdigest() if compiled.exists() else None})
    write_json(out / 'native-preflight.json', report)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, required=True, help='New local output directory; must not exist')
    parser.add_argument('--plan-id', type=UUID, help='Reuse this UUID to reproduce the same source and request identities')
    parser.add_argument('--lean', type=Path, help='Optional exact native 4.36.0 compiler for offline preflight')
    args = parser.parse_args()
    plan_id = args.plan_id or uuid4()
    out = write_plan(args.out, plan_id)
    if args.lean is not None:
        report = preflight(out, plan_id, args.lean)
        print(f'Native preflight: {len(report["results"])} distinct source revisions checked locally')
    print(f'Prepared {MAX_JOBS} planned jobs in {out}; no submissions')


if __name__ == '__main__':
    main()
