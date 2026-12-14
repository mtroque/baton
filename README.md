# baton

Hand working context from one coding agent to another. `baton` reads the
workspace and the agent's own session log, writes a structured brief to
`.baton/handoff.md`, and launches `claude`, `codex`, or `agy` already pointed
at it.

Built for the moment you hit a rate limit mid-feature, want a second opinion
from a different model, or finish planning in one harness and want to execute
in another.

```sh
baton pack              # write / refresh .baton/handoff.md (--explain shows sources)
baton to codex          # reuse a fresh brief or pack, then launch codex seeded with it
baton to agy "focus on the nix wiring"
baton show              # print the brief (or `--archive 1` for an earlier one)
baton edit              # open it in $EDITOR
baton log               # earlier briefs for this repo
baton watch             # context pressure for the active session
baton install           # register /baton + PreCompact hooks in all three CLIs
baton uninstall         # remove only the skills and hooks baton installed
baton mcp               # run the MCP stdio server (baton_pack/show/log/watch)
```

## How a brief gets written

Two sources, strictly separated.

**Facts** come from `git` -- branch, diff stat, changed files, recent commits.
An agent recalling its own diff from memory gets it wrong, so nothing it says
about the diff is used.

**Judgment** -- the goal, decisions and their rationale, failed attempts, the
next step -- comes from the agent that is *still running*, because that
reasoning mostly never reached disk. `baton install` adds a `/baton` skill to
each harness; running it has the agent write the narrative and call
`baton pack --from-agent <file>`.

When no agent is live (`baton pack` on its own), baton falls back to reading
the session log directly: recent prompts, the final assistant message of each
turn, and tool failures. That is instant and offline. `--llm` additionally
pipes the result through `claude -p` / `codex exec` / `agy -p`, reusing that
CLI's existing login -- no API key.

## Where things live

- `.baton/handoff.md` in the repo, added to `.git/info/exclude` on first pack
  so it never dirties `git status`. `info/exclude` rather than `.gitignore`:
  the rule is this machine's business, not something to commit.
- `~/.local/state/baton/<repo>-<hash>/` keeps a timestamped copy of every
  brief, and is the whole home for the artifact when you are not in a git
  repo.

## Session log formats

Each harness stores conversations differently; the extractors are written
against what is actually on disk, not documentation.

| Harness | Source | Notes |
| --- | --- | --- |
| `claude` | `~/.claude/projects/<encoded-cwd>/<uuid>.jsonl` | Directory name is the cwd with every non-alphanumeric character replaced by `-`. The encoding is lossy, so a candidate is confirmed against the `cwd` recorded inside the file. |
| `codex` | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` | Not partitioned by directory -- matched on `session_meta.cwd`. `event_msg/task_complete` carries `last_agent_message`, which is the turn's conclusion. Reasoning is encrypted and unusable. |
| `agy` | `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl` | Plaintext mirror of the conversation. `conversations/<id>.db` is **not** read: it stores protobuf blobs with no shipped schema. `history.jsonl` maps a workspace to its conversation id. |

### Known limits

- **Quota is invisible.** `baton watch` reports context-window pressure, which
  the logs do support (codex even records `model_context_window`). No harness
  writes its plan or rate-limit standing to disk, so nothing here can warn you
  at "98% of your weekly usage" -- `PreCompact` means *context* is nearly
  spent, which is a different thing and can fire in a session that is nowhere
  near your quota.
- **Claude's logs record no exit code**, only an `is_error` flag. A shell
  command that fails inside a pipeline the harness considers successful cannot
  be detected on the cold path, so it will be missing from "Failed attempts".
  The in-session path has no such gap -- the agent knows what broke.
- **agy records no context window**, so `watch` reports raw tokens there.

## Install

Standalone flake. In your own flake's inputs:

```nix
inputs.baton = {
  url = "github:mtroque/baton";
  inputs.nixpkgs.follows = "nixpkgs";
};
```

then, wherever packages are declared:

```nix
home.packages = [ inputs.baton.packages.${pkgs.stdenv.hostPlatform.system}.default ];
```

Working on baton itself, point the input at the checkout instead. Prefer
`git+file:///path/to/baton` over `path:`: a `path:` input copies the entire
tree into the store on every evaluation, and `target/` is a few hundred
megabytes. The tradeoff is that `git+file:` sees only committed work.

Without Nix, `cargo install --path .` works too; `git` must be on `PATH`.

Then once, to register the `/baton` skill and the hooks:

```sh
baton install
```

`install` merges into `~/.claude/settings.json`, `~/.codex/hooks.json` and the
three skills directories. It never overwrites a hook it did not write (a
`.baton-bak` copy is made before the first edit), and re-running it is
idempotent. `baton uninstall` removes only baton's own entries and generated
skills.

## MCP server

`baton mcp` runs a JSON-RPC 2.0 MCP stdio server over the same `baton-core`
operations, exposing `baton_pack`, `baton_show`, `baton_log`, and `baton_watch`.
An MCP-capable agent can pass its narrative directly to `baton_pack` without
writing a temporary file or shelling out.

## Development

```sh
nix develop -c cargo test
nix develop -c cargo clippy --all-targets -- -D warnings
nix build .#baton
```

`baton-core` holds all extraction, serialization, and high-level operations
(`ops` and `mcp`); the `baton` binary is a thin shell over it.
