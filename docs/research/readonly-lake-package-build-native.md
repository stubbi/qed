# Native read-only package build test

The optional `package_build_native` integration test exercises the exact
`PackageBuildPlan` command on macOS with stock Lean 4.33.1 and Lake. To run it,
set `QED_NATIVE_LEAN` to the absolute directory of the independently obtained
and checked release (the directory containing `bin/lean` and `bin/lake`):

```sh
QED_NATIVE_LEAN=/absolute/path/to/lean-4.33.1-darwin_aarch64 \
  cargo test -p qed-verify --test package_build_native -- --nocapture
```

The test creates both source packages and every staging directory under one
fresh test directory. It builds a small Base library, copies its output tree
into the selected dependency directory, and copies its cache artifacts and
outputs into the second run's private cache. The old mapping file is not
copied. Mid declares a benign fixture Git pin. A generated stock Lake package
override binds it to the staged Base tree; the test does not fetch a repository.

The test runs the generated command and environment through `sandbox-exec`.
The profile denies network and filesystem writes outside the command's
writable and scratch directories. The test checks the actual Mid setup JSON
selects the staged Base module. It compares the entire staged tree before and
after, including SHA-256, mode and modification time, and confirms that Base's
original cache is unchanged. The new mapping must contain only Mid's newly
built module. The test fails if Lake builds Base again or selects another import
path.

The first recorded native run on 8 Dec 2026 built Base in 1.950 seconds and Mid
in 0.359 seconds, with one new Mid mapping row. These are diagnostics for the
local stock Lake command, not QED timing measurements. This test does not use
the Linux or gVisor executor, enforce the production resource policy, qualify
source or dependency admission, or run any independent proof replay. It is
skipped without the environment variable and on non-macOS systems.
