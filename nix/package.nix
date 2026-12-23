{
  lib,
  rustPlatform,
  gitMinimal,
}:
let
  project = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).package;
in
rustPlatform.buildRustPackage {
  pname = "brain";
  inherit (project) version;
  cargoLock.lockFile = ../Cargo.lock;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../README.md
      ../brain.usage.kdl
      # The policy test compares the first and scans the second.
      ../docs/contracts.md
      ../formal
      ../src
      ../integrations/pi
      ../skills
      ../tests
    ];
  };

  nativeCheckInputs = [ gitMinimal ];
  preCheck = ''
    export HOME="$TMPDIR/test-home"
    mkdir -p "$HOME"
  '';

  # Use the installer itself so the declarative Pi link has exactly the same
  # contents as a file the CLI recognizes on the next upgrade.
  postInstall = ''
    export HOME="$TMPDIR/install-home"
    mkdir -p "$HOME"
    "$out/bin/brain" install --pi
    install -Dm444 "$HOME/.pi/agent/extensions/brain-brief.ts" "$out/share/brain/pi/brain-brief.ts"
    cp -r skills "$out/share/brain/"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test "$("$out/bin/brain" --version)" = "brain ${project.version}"
    test "$("$out/bin/brain" resume --json)" = "[]"
    runHook postInstallCheck
  '';

  meta = {
    inherit (project) description;
    homepage = project.repository;
    mainProgram = "brain";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
