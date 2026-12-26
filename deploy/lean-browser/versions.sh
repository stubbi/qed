# shellcheck shell=bash
# What deploy/lean-browser/build.sh builds with. LEAN_TAG must be the course's toolchain
# (web/courses/lean-4-from-scratch.json); build.sh refuses another.
LEAN_TAG=v4.36.0
LEAN_COMMIT=611c117bfaf7b7ae1cfcf246ce6fba31e8f509e9
# The Emscripten release of leanprover/lean4#16142, which the patches were written against
EMSDK_VERSION=6.0.13
