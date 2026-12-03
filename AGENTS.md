# Working in this repo

A Rust workspace: `baton-core` (library -- all logic) and `baton` (CLI shell).
`README.md` explains what baton does and documents the three session-log
formats; read it first.

## Rules

- **No cargo on PATH.** There is deliberately no Rust toolchain in the user's
  home-manager packages. Use `nix develop -c cargo <...>` for everything.
- **Keep logic in `baton-core`.** The binary parses argv and prints; anything
  reusable belongs in the library so `baton mcp` can call it later.
- **Never let the agent narrative supply facts.** `Handoff::merge_narrative`
  takes only the judgment sections. Branch, diff stat and file lists always
  come from `git`, because that is the half an agent gets wrong.
- **Session-log parsing is reverse-engineered.** Every format assumption is
  load-bearing and undocumented upstream. When you change an extractor, add a
  test with a real-shaped fixture inline -- the existing tests were written
  against bytes actually found on disk, and that is the only thing keeping a
  harness upgrade from silently emptying a handoff.
- **`install` merges, never overwrites.** Those dotfiles carry other tools'
  hooks. The `baton-handoff-hook` marker is how baton finds its own entry.
- **Say what is not knowable.** Quota/rate-limit usage is not on disk. Do not
  add a feature that estimates it and presents the guess as a number.
- **Comment the why, not the what.** Explain the failure a line prevents.

## Verifying

```sh
nix develop -c cargo test
nix develop -c cargo clippy --all-targets -- -D warnings
nix build .#baton
```

Test the real extractors against this machine's own logs, which is the only
true end-to-end check:

```sh
nix develop -c cargo run -- pack --stdout
```
