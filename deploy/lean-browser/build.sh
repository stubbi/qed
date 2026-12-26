#!/usr/bin/env bash
#
# Build Lean for the browser (docs/decisions/0060-lean-in-the-browser.md): Lean at the course's
# toolchain, compiled to wasm32 with Emscripten and patched (patches/), linked with QED's entry
# points (QedBrowser.lean, qed_browser.c) into qedlean.js and qedlean.wasm, next to the `.olean`
# files of `Init`, which a course file imports.
#
#   deploy/lean-browser/build.sh <threads|single> <out-dir>
#
#   threads  Lean's task manager on pthreads; a page needs cross-origin isolation
#   single   no threads, and patches/0004's task manager; runs on any page
#
# Needs Linux with clang, the i386 multilib packages, cmake, make, python3, git, and Emscripten
# activated (EMSDK set by emsdk_env.sh). LEAN_BROWSER_WORK names the directory for Lean's sources
# and build (default: ./lean-browser-work); a second run reuses it.

set -euo pipefail

variant=${1:-}
out=${2:-}
case $variant in threads | single) ;; *)
  echo "usage: deploy/lean-browser/build.sh <threads|single> <out-dir>" >&2
  exit 2
  ;;
esac
[[ -n $out ]] || { echo "usage: deploy/lean-browser/build.sh <threads|single> <out-dir>" >&2; exit 2; }
[[ -n ${EMSDK:-} ]] || { echo "FAIL: activate Emscripten first (source emsdk_env.sh)" >&2; exit 2; }
mkdir -p "$out"
out=$(cd "$out" && pwd)

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=deploy/lean-browser/versions.sh
. "$here/versions.sh"
course=$here/../../web/courses/lean-4-from-scratch.json
grep -q "\"toolchain\": \"leanprover/lean4:$LEAN_TAG\"" "$course" ||
  { echo "FAIL: the course is not checked with Lean $LEAN_TAG (deploy/lean-browser/versions.sh)" >&2; exit 1; }
work=${LEAN_BROWSER_WORK:-$PWD/lean-browser-work}/$variant
src=$work/lean4
nproc=$(nproc)

if [[ ! -d $src/.git ]]; then
  mkdir -p "$work"
  git clone --quiet --depth 1 --branch "$LEAN_TAG" https://github.com/leanprover/lean4 "$src"
fi
commit=$(git -C "$src" rev-parse HEAD)
[[ $commit == "$LEAN_COMMIT" ]] || { echo "FAIL: $LEAN_TAG is $commit, not $LEAN_COMMIT" >&2; exit 1; }

patches=(0001-upstream-wasm 0002-extern-signatures 0003-qed-browser)
[[ $variant == single ]] && patches+=(0004-sequential-tasks)
for p in "${patches[@]}"; do
  # ask the tree whether a patch is in, rather than remembering it
  if git -C "$src" apply --reverse --check "$here/patches/$p.patch" 2>/dev/null; then
    echo "patch $p: already applied"
  else
    git -C "$src" apply "$here/patches/$p.patch"
    echo "patch $p: applied"
  fi
done
cp "$here/QedBrowser.lean" "$src/src/QedBrowser.lean"
cp "$here/qed_browser.c" "$src/src/qed_browser.c"

emscripten=$EMSDK/upstream/emscripten
opts=(
  # stage0 is a native 32-bit Lean, so that the `.olean` files it writes fit wasm32
  -DCMAKE_C_COMPILER_WORKS=1 -DSTAGE0_USE_GMP=OFF
  "-DSTAGE0_LEAN_EXTRA_CXX_FLAGS=-m32 -msse2 -mfpmath=sse -DLEAN_DEFAULT_THREAD_STACK_SIZE=33554432"
  "-DSTAGE0_LEANC_OPTS=-m32 -msse2 -mfpmath=sse" -DSTAGE0_LEAN_EXTRA_LINKER_FLAGS=-m32
  -DSTAGE0_CMAKE_C_FLAGS=-m32 -DSTAGE0_CMAKE_CXX_COMPILER=clang++ -DSTAGE0_CMAKE_C_COMPILER=clang
  -DSTAGE0_CMAKE_EXECUTABLE_SUFFIX= -DSTAGE0_PKG_CONFIG_EXECUTABLE=/usr/bin/i386-linux-gnu-pkg-config
  -DSTAGE0_CMAKE_LIBRARY_PATH=/usr/lib/i386-linux-gnu/
  -DUSE_GMP=OFF -DMMAP=OFF -DSTAGE0_MMAP=OFF -DUSE_MIMALLOC=OFF
  "-DCMAKE_AR=$emscripten/emar"
  "-DCMAKE_TOOLCHAIN_FILE=$emscripten/cmake/Modules/Platform/Emscripten.cmake"
  -DLEAN_INSTALL_SUFFIX=-linux_wasm32
)
[[ $variant == single ]] && opts+=(-DMULTI_THREAD=OFF)

cd "$src"
[[ -f build/CMakeCache.txt ]] || cmake --preset release -B build "${opts[@]}"
time make -C build stage1-configure -j"$nproc"
time make -C build stage1 -j"$nproc"

stage1=$src/build/stage1
# The module has no `main`, so the runtime stays up between calls. 32 MB of stack: elaboration
# recurses deeply, and Emscripten's default is 64 KB.
link=(
  --no-entry -sEXIT_RUNTIME=0 -sMODULARIZE=1 -sEXPORT_NAME=createQedLean
  -sENVIRONMENT=web,worker,node -sSTACK_SIZE=32MB -sINITIAL_MEMORY=256MB -sMAXIMUM_MEMORY=4GB
  -sEXPORTED_RUNTIME_METHODS=FS,ENV,UTF8ToString,lengthBytesUTF8,stringToUTF8,HEAPU8
)
# Lean starts workers while a check runs, which a worker can only take from a pool started ahead
[[ $variant == threads ]] && link+=(-sPTHREAD_POOL_SIZE=8)
(cd "$src/src" && time make -f "$stage1/stdlib.make" qedlean -j"$nproc" QED_LINK_FLAGS="${link[*]}" 2>&1 |
  tee "$work/qedlean-link.log")
# wasm-ld replaces a call whose signature differs from the definition with a trap
if grep -n 'signature mismatch' "$work/qedlean-link.log"; then
  echo "FAIL: function signature mismatches in the link, listed above" >&2
  exit 1
fi

mkdir -p "$out/lib"
cp "$stage1/bin/qedlean.js" "$stage1/bin/qedlean.wasm" "$out/"
# the library a file without a header imports: `Init` and its modules, every part Lean reads
(cd "$stage1/lib/lean" && find . -maxdepth 1 -name 'Init.*' -print && find ./Init -type f -print) |
  grep -E '\.(olean|ir)(\.[a-z]+)?$' | (cd "$stage1/lib/lean" && xargs cp --parents -t "$out/lib")
python3 -I "$here/manifest.py" "$out" "$variant" "$LEAN_TAG" "$LEAN_COMMIT" "$EMSDK_VERSION" \
  "$(git -C "$here" rev-parse HEAD)"
