{
  lib,
  python314Packages,
}:
let
  project = (builtins.fromTOML (builtins.readFile ../pyproject.toml)).project;
in
python314Packages.buildPythonApplication {
  pname = project.name;
  inherit (project) version;
  pyproject = true;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../pyproject.toml
      ../README.md
      ../src
    ];
  };

  build-system = [ python314Packages.hatchling ];
  dependencies = [ python314Packages.prompt-toolkit ];

  # Home Manager builds need a working installed CLI, without a terminal
  # or the development tools used by the full flake check.
  installCheckPhase = ''
    runHook preInstallCheck
    export HOME="$TMPDIR/home"
    mkdir -p "$HOME"
    brain="$out/bin/brain"
    test "$("$brain" --version)" = "brain ${project.version}"
    "$brain" index
    "$brain" stats
    test "$("$brain" list --json)" = "[]"
    test "$("$brain" search smoke-test --json)" = "[]"
    runHook postInstallCheck
  '';

  # The Pi extension as `brain install --pi` writes it, for a Home Manager `home.file` to link.
  postInstall = ''
    install -Dm444 src/brain/integrations/pi/brain-brief.ts "$out/share/brain/pi/brain-brief.ts"
    substituteInPlace "$out/share/brain/pi/brain-brief.ts" \
      --replace-fail '|| "brain";' "|| \"$out/bin/brain\";"
  '';

  pythonImportsCheck = [
    "brain"
    "brain.cli"
    "brain.cli.tui"
    "compression.zstd"
    "sqlite3"
  ];

  meta = {
    inherit (project) description;
    homepage = "https://github.com/thehumanworks/brain";
    mainProgram = "brain";
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
  };
}
