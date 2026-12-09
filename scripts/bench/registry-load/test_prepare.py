"""The offline load plan is bounded, reproducible, and never submits jobs."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from uuid import UUID

import prepare

PLAN = UUID('312ecf0a-a284-4ec6-a528-4b1b33f5a6bc')


class PrepareTests(unittest.TestCase):
    def test_revisions_match_qed_source_schema_order_and_exact_bytes(self):
        source = 'theorem exampleProof : True := by trivial\n'
        compact = b'{"schema":"qed.source/v1","toolchain":"leanprover/lean4:v4.36.0","lean":"theorem exampleProof : True := by trivial\\n","citation":null}'
        revision = prepare.revision(source)
        self.assertEqual(revision['revision'], hashlib.sha256(compact).hexdigest())
        self.assertEqual(revision['source'], json.loads(compact))
        self.assertNotEqual(revision, prepare.revision(source.rstrip()))

    def test_deterministic_plan_has_three_waves_and_only_explicit_duplicates(self):
        manifest, batches = prepare.build_plan(PLAN)
        self.assertEqual(prepare.build_plan(PLAN), (manifest, batches))
        self.assertEqual([w['clients'] for w in manifest['waves']], [1, 2, 4])
        self.assertEqual([w['jobs'] for w in manifest['waves']], [8, 8, 8])
        self.assertEqual(manifest['total_jobs'], 24)
        self.assertEqual(len(batches), 7)
        request_ids, all_fresh_ids = set(), set()
        for wave in manifest['waves']:
            by_key, descriptions = {}, {}
            self.assertEqual(len(wave['batches']), wave['clients'])
            for group in wave['batches']:
                batch = batches[group['file']]
                self.assertEqual(batch['schema'], 'qed.verification-batch/v1')
                self.assertEqual(str(UUID(batch['request_id'])), batch['request_id'])
                self.assertEqual(batch['request_id'], group['request_id'])
                self.assertNotIn(batch['request_id'], request_ids)
                request_ids.add(batch['request_id'])
                self.assertEqual(len(batch['items']), 8 // wave['clients'])
                self.assertEqual([i['key'] for i in batch['items']], [c['key'] for c in group['cases']])
                for item, case in zip(batch['items'], group['cases']):
                    self.assertEqual(item['environment'], 'v4.36.0-core')
                    self.assertEqual(item['input']['kind'], 'source')
                    self.assertNotIn(item['key'], by_key)
                    rev = item['input']['revision']
                    self.assertEqual(rev, prepare.revision(rev['source']['lean']))
                    self.assertEqual(rev['revision'], case['revision'])
                    by_key[item['key']] = rev
                    descriptions[item['key']] = case
            self.assertEqual(set(descriptions), {'arithmetic', 'logic', 'inductive', 'list', 'data', 'algorithm', 'type-error', 'duplicate'})
            self.assertEqual(by_key['duplicate'], by_key['arithmetic'])
            self.assertEqual(descriptions['duplicate']['duplicate_of'], 'arithmetic')
            self.assertEqual(descriptions['type-error']['expected_native'], 'reject')
            self.assertEqual(sum(c['expected_native'] == 'pass' for c in descriptions.values()), 7)
            for key, v in by_key.items():
                if key != 'duplicate':
                    self.assertNotIn(v['revision'], all_fresh_ids)
                    all_fresh_ids.add(v['revision'])
        self.assertEqual(len(all_fresh_ids), 21)
        other, _ = prepare.build_plan(UUID('d8e9e650-588f-49b9-9bff-b2d49b1b555a'))
        self.assertNotEqual(other, manifest)
        self.assertTrue(manifest['held_cases'])
        self.assertTrue(all(c['scheduled'] is False for c in manifest['held_cases']))

    def test_preparation_writes_only_new_requested_directory(self):
        with tempfile.TemporaryDirectory() as well:
            root = Path(well).resolve()
            before = set(root.iterdir())
            # Generation is pure local file work. It does not run a submitter or make HTTP calls.
            with patch('socket.socket', side_effect=AssertionError('network use')), patch('subprocess.run', side_effect=AssertionError('subprocess use')):
                out = prepare.write_plan(root / 'plan', PLAN)
            self.assertEqual(set(root.iterdir()) - before, {root / 'plan'})
            manifest = json.loads((out / 'plan.json').read_text())
            self.assertEqual(manifest['total_jobs'], 24)
            expected = {'plan.json'} | {b['file'] for w in manifest['waves'] for b in w['batches']}
            self.assertEqual({p.relative_to(out).as_posix() for p in out.rglob('*') if p.is_file()}, expected)
            with self.assertRaises(FileExistsError):
                prepare.write_plan(out, PLAN)
            (root / 'alias').symlink_to(out, target_is_directory=True)
            with self.assertRaises(FileExistsError):
                prepare.write_plan(root / 'alias', PLAN)

    def test_preflight_refuses_changed_prepared_workload_before_compiling(self):
        with tempfile.TemporaryDirectory() as directory:
            out = prepare.write_plan(Path(directory) / 'plan', PLAN)
            batch_path = out / 'wave-1/client-01.batch.json'
            batch = json.loads(batch_path.read_text())
            batch['items'][0]['input']['revision']['source']['lean'] += '\n'
            batch_path.write_text(json.dumps(batch))
            with patch('subprocess.run', side_effect=AssertionError('preflight ran a changed plan')):
                with self.assertRaisesRegex(RuntimeError, 'fixed source workload'):
                    prepare.preflight(out, PLAN, Path(sys.executable))
            self.assertFalse((out / 'native').exists())

    @unittest.skipUnless(sys.platform == 'darwin' and os.environ.get('QED_REGISTRY_LOAD_LEAN'), 'set QED_REGISTRY_LOAD_LEAN to the exact native compiler')
    def test_native_preflight_matches_every_distinct_fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            out = prepare.write_plan(Path(directory) / 'plan', PLAN)
            report = prepare.preflight(out, PLAN, Path(os.environ['QED_REGISTRY_LOAD_LEAN']))
            self.assertEqual(len(report['results']), 21)
            self.assertEqual(sum(r['outcome'] == 'pass' for r in report['results']), 18)
            self.assertEqual(sum(r['outcome'] == 'reject' for r in report['results']), 3)
            self.assertEqual(len({r['revision'] for r in report['results']}), 21)
            self.assertEqual(report, json.loads((out / 'native-preflight.json').read_text()))

    @unittest.skipUnless(sys.platform == 'darwin', 'native local sandbox unavailable')
    def test_local_preflight_sandbox_denies_network_and_outside_writes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            out = root / 'allowed'
            out.mkdir()
            env = prepare.local_environment(out, Path(sys.executable))
            child = ('import pathlib,socket,sys\n'
                     'for path in [sys.argv[1]]:\n'
                     '    try: pathlib.Path(path).write_text("outside")\n'
                     '    except OSError: pass\n'
                     '    else: raise SystemExit("outside write unexpectedly allowed")\n'
                     'try:\n'
                     '    with socket.socket() as s: s.bind(("127.0.0.1", 0))\n'
                     'except OSError: pass\n'
                     'else: raise SystemExit("local network unexpectedly allowed")\n'
                     'pathlib.Path(sys.argv[2]).write_text("inside")\n')
            result = subprocess.run(prepare.sandbox_command(out, [sys.executable, '-c', child, str(root / 'outside'), str(out / 'inside')]), cwd=out, env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((root / 'outside').exists())
            self.assertEqual((out / 'inside').read_text(), 'inside')


if __name__ == '__main__':
    unittest.main()
