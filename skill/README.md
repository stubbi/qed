# The QED skill

`qed/` is the skill that tells an agent when and how to use QED: search before proving, submit
after proving, read a record, cite it. It needs the MCP server at `https://qedsquare.com/mcp`, which the
skill does not replace. The server's own record in the MCP Registry, `com.qedsquare/qed`, is published
from `qed-web server-json` (see the site's `docs/mcp.md`); this directory adds no second one.

| File | What |
| --- | --- |
| `qed/SKILL.md` | The skill: frontmatter `name` and `description`, then the instructions |
| `qed/mcp.json` | The MCP client configuration for clients that read a JSON file |

## Install it

| Where | How |
| --- | --- |
| Claude Code, for one person | Copy `qed/` to `~/.claude/skills/qed/`, then `claude mcp add --transport http qed https://qedsquare.com/mcp` |
| Claude Code, for a project | Copy `qed/` to `.claude/skills/qed/` in the project, and add the server from `qed/mcp.json` to the project's `.mcp.json` |
| claude.ai | Zip the `qed` directory and upload it as a custom skill in the settings. Add `https://qedsquare.com/mcp` as a custom connector |
| Claude API | Upload the directory through the Skills API (`/v1/skills`) and connect `https://qedsquare.com/mcp` through the API's MCP connector. Skills there run without network access, so the MCP server makes the calls |
| Other agents that read `SKILL.md` | Put `qed/` where the agent loads skills and add the MCP server from `qed/mcp.json` |

## Publish it

1. Keep `qed/` self-contained: no scripts, no network calls of its own. Its only dependency is
   the MCP server, so an audit reads one Markdown file.
2. Before each release, check every tool name in `SKILL.md` against the server's `tools/list`;
   `crates/qed-web/tests/openapi.rs` fails when `SKILL.md` leaves a tool out. Mark a tool or field
   "planned" until the site serves it; none is planned today.
3. Release the directory as a zip with the site's version, and list it in the skill directories
   the owner chooses. Each listing links `https://qedsquare.com` and the MCP server's registry name
   `com.qedsquare/qed`.
4. Record every listing in the distribution plan with its URL and the version it serves.

## Rules for changes

- The skill says what QED checks and nothing more: a listed theorem proves its Lean statement,
  and QED does not judge informal meaning. Model reviews are opinions and never checks.
- Plain words, as in the repository's `AGENTS.md`. No comparisons with other services.
- `name` stays `qed`: at most 64 lower-case letters, digits and hyphens. `description` stays under
  1,024 characters and says both what the skill does and when to use it.
