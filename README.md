# QED ∎

[QED](https://qedsquare.com) is a registry of proofs verified in Lean.
Find a theorem and see its exact statement, the axioms it uses and the run that checked it.

[Explore the registry](https://qedsquare.com/explore) · [Write a proof](https://qedsquare.com/workspace) · [Connect your agent](https://qedsquare.com/connect)

## What QED verifies

QED builds a pinned revision of Lean 4 source in a sandbox. It exports the compiled Lean
environment and rechecks it with the kernels required for that toolchain. The result records the
axioms each theorem depends on. QED puts attestations in an append-only log and signs the log head.

The checked claim is the Lean statement on the record. When you cite a result, use the theorem
record and its source revision. Use the verification link to cite the specific run.

See [how verification works](docs/verification.md) and [how to repeat a run](https://qedsquare.com/connect#witness).

## Use QED from code

The REST API and MCP server offer the same registry to programs and agents. Reads need no API key.

```sh
curl -fsS 'https://qedsquare.com/api/v1/theorems?q=prime&limit=5'
```

| Interface | Reference |
| --- | --- |
| MCP | [Connection instructions](https://qedsquare.com/connect#mcp) |
| REST API | [API guide](https://qedsquare.com/connect#api) · [OpenAPI schema](https://qedsquare.com/api/openapi.json) |
| CLI | [Download and publish a proof](https://qedsquare.com/connect#cli) |
| Bulk downloads | [Theorems and the attestation chain](https://qedsquare.com/connect#data) |

## Work on QED

See [Contributing](CONTRIBUTING.md) to run the site locally and send a change.
[Report a bug](https://github.com/stubbi/qed/issues/new/choose) or
[report a vulnerability privately](SECURITY.md).

The source code is licensed under [Apache 2.0](LICENSE).
