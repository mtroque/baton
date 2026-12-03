# The derivation lives here rather than inline in flake.nix so ~/nixos can
# `callPackage` it directly through an overlay if the flake input is ever
# dropped.
{
  lib,
  rustPlatform,
  makeWrapper,
  git,
}:

rustPlatform.buildRustPackage {
  pname = "baton";
  version = "0.1.0";

  src = lib.cleanSource ./.;

  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ makeWrapper ];

  # baton shells out to `git` for every fact it reports, and to the agent
  # CLIs to launch them. git is a hard dependency and is pinned here; the
  # agent CLIs are intentionally *not*, because which ones are installed is
  # the user's choice and a missing one is reported, not fatal.
  postInstall = ''
    wrapProgram $out/bin/baton --prefix PATH : ${lib.makeBinPath [ git ]}
  '';

  meta = {
    description = "Hand working context between claude, codex, and agy";
    mainProgram = "baton";
    platforms = lib.platforms.unix;
    license = lib.licenses.mit;
  };
}
