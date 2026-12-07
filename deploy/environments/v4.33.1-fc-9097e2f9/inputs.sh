# Reviewed, immutable source and toolchain pins.
ID=v4.33.1-fc-9097e2f9
TOOLCHAIN=leanprover/lean4:v4.33.1
TOOLCHAIN_DIR=/opt/lean/v4.33.1
FC_COMMIT=9097e2f90e66d2f6244209cb1c07f7120d17ec53
FC_REPO=https://github.com/google-deepmind/formal-conjectures
MANIFEST_SHA256=c8ffc0d59f492007162fe54c68396e4b9f2f305fcf69210a7fbaf0b18fcd8cd9
TOOLCHAIN_SHA256=3aac669c7a910ec2389f4e4f921b605adf6ebf2d1e0c9b9cd0be4d33f3f5db71
LAKEFILE_SHA256=738c804c3de5a7e7146e87ae08e0274dd117d52f477e08cd3dd9f3260cdc579c
ROOT=/opt/env/$ID
WORKSPACE=$ROOT/workspace
export PATH="$TOOLCHAIN_DIR/bin:$PATH"
export LEAN_SYSROOT="$TOOLCHAIN_DIR"
export HOME=/tmp/qed-library-home
export MATHLIB_NO_CACHE_ON_UPDATE=1
export npm_config_cache=/tmp/qed-widget-npm-cache
export npm_config_audit=false
export npm_config_fund=false
WIDGET_LOCK_SHA256=3850e21b0823d6200db6da336ce1bd17a463db97ce314585ae47ed81a7327a7d
# The base job builds these default targets, which hold Mathlib's import closure. The modules
# under SHARD_DIR, the remaining default target, import only the base and each other; they
# build in parallel shards (ADR 0020).
BASE_TARGETS="FormalConjecturesForMathlib FormalConjecturesUtil"
SHARD_DIR=FormalConjectures
