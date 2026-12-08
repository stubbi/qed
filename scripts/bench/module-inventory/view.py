#!/usr/bin/env python3
"""Measure Lean's actual private import state for ordinary trusted local fixtures.

This is held native research, not a sandbox, a replay verdict or admission.
Never point it at uploaded, untrusted or adversarial compiled objects.
"""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

import inventory as inv

HERE = Path(__file__).resolve().parent
HELPER = HERE.parents[2] / "deploy/lean/replay/QedModules.lean"
MAX_VIEW_MODULES = 2048
MAX_REGIONS = 10240
MAX_PART_BYTES = 32 * 1024 * 1024
MAX_SNAPSHOT_BYTES = 512 * 1024 * 1024
MAX_RAW_OUTPUT = 16 * 1024 * 1024
MAX_REPORT_BYTES = 32 * 1024 * 1024
MAX_SECONDS = 240
FLAGS = (
    "import_all", "is_exported", "is_meta", "has_data", "ir_phases", "needs_ir_trans",
    "data_is_module", "declared_imports",
)
CHOICES = ("main_data_candidates", "ir_data_candidates", "server_data_candidates")


def canonical(value):
    """Research JSON identity, not a production manifest or attestation schema."""
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")


def digest(value):
    return hashlib.sha256(canonical(value)).hexdigest()


def fail(message):
    raise inv.InventoryError(message)


def remaining(deadline, limit):
    left = deadline - time.monotonic()
    if left <= 0:
        fail("effective-view research deadline exceeded")
    return min(left, limit)


def run_lean(lean, work, env, fixture, toolchain, mode, targets, deadline):
    command = [
        str(lean), "-M", "2048", "-j", "1", "--run", "ModuleView.lean",
        str(fixture), str(toolchain), mode, *targets,
    ]
    result = subprocess.run(
        command, cwd=work, env=env, capture_output=True, timeout=remaining(deadline, 60),
    )
    if result.returncode:
        diagnostic = (result.stderr or result.stdout)[-4096:].decode(errors="replace").strip()
        fail(f"pinned Lean effective-view reader failed ({result.returncode}): {diagnostic}")
    if len(result.stdout) > MAX_RAW_OUTPUT:
        fail("effective-view reader output exceeds its bound")
    views = json.loads(result.stdout)
    if len(views) != len(targets) or [v["target"] for v in views] != list(targets):
        fail("effective-view target list differs from the request")
    if any(v["mode"] != mode for v in views):
        fail("effective-view mode differs from the request")
    return views


def normalize_region(region, roots):
    actual = Path(region["path"]).resolve(strict=True)
    for origin, root in roots.items():
        if actual.is_relative_to(root):
            relative = actual.relative_to(root)
            if not actual.is_file():
                fail("observed region is not a regular file")
            size = region["bytes"]
            if not isinstance(size, int) or not 0 < size <= MAX_PART_BYTES:
                fail("observed region exceeds the per-part research bound")
            if actual.stat().st_size != size:
                fail("observed region size differs from actual file length")
            return {"origin": origin, "path": relative.as_posix(), "bytes": size}
    fail("observed region escaped the explicit fixture and toolchain roots")


def normalize_group(regions, roots, module, roles):
    if len(regions) > len(roles):
        fail("unexpected observed part count")
    result = []
    for region, role in zip(regions, roles):
        identity = normalize_region(region, roots)
        if identity["path"] != inv.part_path(module, role).as_posix():
            fail("observed region path differs from its actual module and part index")
        result.append(identity)
    return result


def normalize_view(raw, roots):
    """Bind each actual region to an explicit logical root and ordered relative file path.

    The reader supplies actual module groups and pointer-match candidates. This code
    verifies the physical path for each group slot, not a guessed import selection.
    """
    if raw["global_level"] != "private" or raw["load_ir_sig"] or raw["trust_level"] != 0:
        fail("unexpected private replay-style import settings")
    if raw["finalized_is_module"] != (raw["mode"] != "fresh"):
        fail("unexpected finalized module-system flag")
    result = {k: v for k, v in raw.items() if k not in ("modules", "finalized_regions", "target_loaded_oleans")}
    names = set()
    modules = []
    for module in raw["modules"]:
        name = module["module"]
        if name in names or len(names) >= MAX_VIEW_MODULES:
            fail("duplicate or excessive effective module names")
        names.add(name)
        data = {k: v for k, v in module.items() if k not in ("oleans", "ir_parts")}
        data["oleans"] = normalize_group(module["oleans"], roots, name, inv.PARTS[:3])
        data["ir_parts"] = normalize_group(module["ir_parts"], roots, name, inv.PARTS[3:])
        count = len(data["oleans"]) + len(data["ir_parts"])
        for field in CHOICES:
            candidates = data[field]
            if candidates != sorted(set(candidates)) or any(
                not isinstance(i, int) or not 0 <= i < count for i in candidates
            ):
                fail("reader's data-choice candidate index is invalid")
        modules.append(data)
    result["modules"] = modules
    actual = [normalize_region(r, roots) for r in raw["finalized_regions"]]
    grouped = [r for m in modules for r in m["oleans"]] + [r for m in modules for r in m["ir_parts"]]
    if actual != grouped or len(actual) > MAX_REGIONS:
        fail("finalized region order differs from the actual import state groups")
    if len({(r["origin"], r["path"]) for r in actual}) != len(actual):
        fail("finalized import view contains a repeated physical region path")
    result["finalized_regions"] = actual
    target = normalize_group(raw["target_loaded_oleans"], roots, raw["target"], inv.PARTS[:3])
    if raw["mode"] == "fresh":
        if target or raw["target_replay_part_index"] is not None or raw["target"] not in names:
            fail("unexpected fresh import target data")
    elif len(target) not in (1, 3) or raw["target_replay_part_index"] != len(target) - 1:
        fail("unexpected per-module target part choice")
    result["target_loaded_oleans"] = target
    return result


def snapshot_part(source_root, destination, region, evidence, total):
    relative = Path(region["path"])
    key = (region["origin"], region["path"])
    if key in evidence:
        fail("duplicate snapshot allocation")
    record = inv.snapshot_file(
        source_root, destination, relative, min(MAX_PART_BYTES, MAX_SNAPSHOT_BYTES - total),
    )
    if record["bytes"] != region["bytes"]:
        fail("copied file length differs from the observed region")
    evidence[key] = record
    return total + record["bytes"]


def with_file_evidence(view, evidence, reader_identity):
    """Every recorded region must name the exact private snapshot bytes."""
    def bind(region):
        record = evidence.get((region["origin"], region["path"]))
        if record is None or record["bytes"] != region["bytes"]:
            fail("view names no exact measured snapshot file")
        return dict(region, sha256=record["sha256"], mode=record["mode"])

    result = dict(view)
    result["modules"] = [
        dict(m, oleans=[bind(r) for r in m["oleans"]], ir_parts=[bind(r) for r in m["ir_parts"]])
        for m in view["modules"]
    ]
    result["target_loaded_oleans"] = [bind(r) for r in view["target_loaded_oleans"]]
    result["finalized_regions"] = [bind(r) for r in view["finalized_regions"]]
    result["research_reader_identity_sha256"] = reader_identity
    result["research_view_sha256"] = digest(result)
    return result


def compare_private_states(per_module, shared):
    """Report observations, never infer equivalence from matching paths or flags."""
    if per_module["target"] != shared["target"]:
        fail("different comparison targets")
    a = per_module["modules"]
    b = shared["modules"]
    a_by_name = {m["module"]: m for m in a}
    b_by_name = {m["module"]: m for m in b}
    flags = []
    for name in sorted(a_by_name.keys() & b_by_name.keys()):
        old, new = a_by_name[name], b_by_name[name]
        changed = {field: [old[field], new[field]] for field in FLAGS if old[field] != new[field]}
        if changed:
            flags.append({"module": name, "fields": changed})
    return {
        "target": per_module["target"],
        "ordered_modules_equal": [m["module"] for m in a] == [m["module"] for m in b],
        "loaded_regions_equal": per_module["finalized_regions"] == shared["finalized_regions"],
        "target_parts_equal": per_module["target_loaded_oleans"] == shared["target_loaded_oleans"],
        "direct_imports_equal": per_module["direct_imports"] == shared["direct_imports"],
        "finalizer_settings_equal": all(
            per_module[f] == shared[f]
            for f in ("global_level", "load_ir_sig", "finalized_is_module", "trust_level")
        ),
        "data_choice_candidates_equal": [
            (m["module"], *(m[f] for f in CHOICES)) for m in a
        ] == [(m["module"], *(m[f] for f in CHOICES)) for m in b],
        "effective_flag_and_declaration_differences": flags,
    }


def measure(lean_root, lib_root, module_set, root_module, targets):
    modules = inv.validate_modules(module_set)
    if root_module not in modules or not 1 <= len(targets) <= 3 or len(set(targets)) != len(targets):
        fail("choose an expected root and one to three distinct targets")
    if not set(targets) <= set(modules):
        fail("view targets must all be in the expected fixture module set")
    lean_root = lean_root.resolve(strict=True)
    lib_root = lib_root.resolve(strict=True)
    files = inv.discover(lib_root, modules)
    deadline = time.monotonic() + MAX_SECONDS
    with tempfile.TemporaryDirectory(prefix="qed-effective-view-") as temp:
        work = Path(temp).resolve()
        home = work / "home"
        home.mkdir()
        fixture = work / "fixture"
        fixture.mkdir()
        toolchain = work / "toolchain"
        toolchain.mkdir()
        # Snapshot the ordinary fixture first. No package sources, scripts or Lake
        # configuration are imported by the reader.
        evidence = {}
        total = 0
        for module in modules:
            for _, relative, _ in files[module]:
                size = (lib_root / relative).stat().st_size
                total = snapshot_part(lib_root, fixture, {
                    "origin": "fixture", "path": relative.as_posix(), "bytes": size,
                }, evidence, total)
        reader = work / "ModuleView.lean"
        helper = work / "QedModules.lean"
        shutil.copyfile(HERE / "ModuleView.lean", reader)
        shutil.copyfile(HELPER, helper)
        env = {"PATH": f"{lean_root}/bin:/usr/bin:/bin", "HOME": str(home), "LC_ALL": "C"}
        identity = inv.toolchain(lean_root, work, env, reader)
        identity["shared_helper_source_sha256"] = inv.binary_digest(helper)
        identity["reference_import_source_sha256"] = {
            name: inv.binary_digest(lean_root / "src/lean" / name)
            for name in ("Lean/CompactedRegion.lean", "Lean/Util/Path.lean", "LeanChecker.lean")
        }
        reader_identity = digest(identity)
        lean = lean_root / "bin/lean"
        original_toolchain = Path(inv.run_checked(
            [str(lean), "--print-libdir"], work, env, 10,
        ).strip()).resolve(strict=True)
        if not original_toolchain.is_relative_to(lean_root):
            fail("toolchain module path escaped the explicit installation")
        inv.run_checked([str(lean), "-M", "1024", "-j", "1", "-o", "QedModules.olean", "QedModules.lean"],
                        work, env, remaining(deadline, 30))
        # Only the copied trusted helper is on the reader's elaboration search path.
        # ModuleView.lean overrides searchPathRef before measuring any fixture imports.
        reader_env = dict(env, LEAN_PATH=str(work))
        original_roots = {"fixture": fixture, "toolchain": original_toolchain}
        frozen_roots = {"fixture": fixture, "toolchain": toolchain}

        # Ask actual private import resolution which toolchain files it loads for
        # the explicit full root. No transitive path selection is guessed from headers.
        raw, = run_lean(lean, work, reader_env, fixture, original_toolchain, "fresh", [root_module], deadline)
        discovery = normalize_view(raw, original_roots)
        fixture_observed = {(r["origin"], r["path"]) for r in discovery["finalized_regions"] if r["origin"] == "fixture"}
        if fixture_observed != set(evidence):
            fail("the explicit private root did not load the complete expected fixture part inventory")
        for region in discovery["finalized_regions"]:
            if region["origin"] == "toolchain":
                total = snapshot_part(original_toolchain, toolchain, region, evidence, total)

        # Independently repeat the same actual API call with only the frozen roots.
        # Compare all ordered paths, effective flags and selected-data candidate indices.
        raw, = run_lean(lean, work, reader_env, fixture, toolchain, "fresh", [root_module], deadline)
        confirmed = normalize_view(raw, frozen_roots)
        if confirmed != discovery:
            fail("repeated private import against the snapshot changed the measured view")
        snapshot_root = with_file_evidence(confirmed, evidence, reader_identity)

        report_bytes = len(canonical(snapshot_root))

        def record_view(raw):
            nonlocal report_bytes
            measured = with_file_evidence(normalize_view(raw, frozen_roots), evidence, reader_identity)
            report_bytes += len(canonical(measured))
            if report_bytes > MAX_REPORT_BYTES:
                fail("effective-view research report exceeds its aggregate bound")
            return measured

        per = []
        fresh = []
        for target in targets:
            for mode, dest in (("per-module", per), ("fresh", fresh)):
                raw, = run_lean(lean, work, reader_env, fixture, toolchain, mode, [target], deadline)
                dest.append(record_view(raw))
        shared = [
            record_view(raw)
            for raw in run_lean(lean, work, reader_env, fixture, toolchain, "shared", targets, deadline)
        ]
        comparisons = [compare_private_states(a, b) for a, b in zip(per, shared, strict=True)]
        result = {
            "schema": "qed.research.module-import-view/v1",
            "scope": "trusted-local-research",
            "toolchain": identity,
            "snapshot_root": snapshot_root,
            "snapshot_bytes": total,
            "snapshot_region_files": len(evidence),
            "views": per + shared + fresh,
            "per_module_shared_observations": comparisons,
        }
        if len(canonical(result)) > MAX_REPORT_BYTES:
            fail("effective-view research report exceeds its aggregate bound")
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lean-root", type=Path, required=True)
    parser.add_argument("--lib-root", type=Path, required=True)
    parser.add_argument("--root-module", required=True, help="ordinary root importing the complete expected fixture")
    parser.add_argument("--target", action="append", required=True, help="one to three targets, in shared replay order")
    parser.add_argument("modules", nargs="+", help="complete expected fixture module set")
    args = parser.parse_args()
    try:
        print(canonical(measure(args.lean_root, args.lib_root, args.modules, args.root_module, args.target)).decode("utf-8"))
    except (inv.InventoryError, OSError, ValueError, subprocess.TimeoutExpired, KeyError, TypeError) as error:
        print(f"effective-view research refused: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
