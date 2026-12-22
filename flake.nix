{
  description = "Local task handoffs and conversation search across Claude Code, Codex and Pi";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Used to check the exported module against the real Home Manager options.
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      home-manager,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ]
      ++ nixpkgs.lib.platforms.darwin;
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor = system: nixpkgs.legacyPackages.${system};
      testTools = pkgs: [
        pkgs.git
        pkgs.nodejs
        (pkgs.python314.withPackages (ps: [
          ps.prompt-toolkit
          ps.hypothesis
          ps.z3-solver
        ]))
      ];
      testSource = nixpkgs.lib.fileset.toSource {
        root = ./.;
        fileset = nixpkgs.lib.fileset.unions [
          ./src
          ./tests
        ];
      };
    in
    {
      homeManagerModules = {
        brain = import ./nix/home-manager.nix { brainPackages = self.packages; };
        default = self.homeManagerModules.brain;
      };

      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          brain = pkgs.callPackage ./nix/package.nix { };
        in
        {
          inherit brain;
          default = brain;
        }
      );

      apps = forAllSystems (system: {
        default = self.apps.${system}.brain;
        brain = {
          type = "app";
          program = nixpkgs.lib.getExe self.packages.${system}.brain;
          meta.description = self.packages.${system}.brain.meta.description;
        };
      });

      checks = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          brain = self.packages.${system}.brain;
        in
        {
          package = brain;
          suite = pkgs.runCommand "brain-tests" { nativeBuildInputs = testTools pkgs; } ''
            export HOME="$TMPDIR/home"
            mkdir -p "$HOME"
            export PYTHONPATH="${testSource}/src"
            python -m unittest discover -s ${testSource}/tests -v
            touch "$out"
          '';
          home-manager = import ./nix/tests/home-manager.nix {
            inherit pkgs brain home-manager;
            module = self.homeManagerModules.default;
          };
          handoff = pkgs.runCommand "brain-handoff" { nativeBuildInputs = [ pkgs.git ]; } ''
            ${pkgs.python314}/bin/python ${./tests/test_handoff.py} ${brain}/bin/brain
            touch "$out"
          '';
          cli = pkgs.runCommand "brain-cli-check" { nativeBuildInputs = [ brain ]; } ''
            export HOME="$TMPDIR/home"
            mkdir -p "$HOME"
            brain --help

            # The installed package carries the Pi extension, and sets the agents up with
            # its own full path.
            brain install --claude --codex --pi
            brain install --check --claude --codex --pi
            grep -F '"command": "${brain}/bin/brain brief --hook"' "$HOME/.claude/settings.json"
            grep -F '"command": "${brain}/bin/brain brief --hook"' "$HOME/.codex/hooks.json"
            grep -F '"UserPromptSubmit":' "$HOME/.claude/settings.json"
            grep -F '"UserPromptSubmit":' "$HOME/.codex/hooks.json"
            grep -Fx 'hooks = true' "$HOME/.codex/config.toml"
            grep -F '|| "${brain}/bin/brain";' "$HOME/.pi/agent/extensions/brain-brief.ts"
            cmp "$HOME/.pi/agent/extensions/brain-brief.ts" ${brain}/share/brain/pi/brain-brief.ts
            brain uninstall --claude --codex --pi
            ! brain install --check --claude --codex --pi
            touch "$out"
          '';
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${system}.brain ];
            packages = testTools pkgs ++ [
              pkgs.uv
              pkgs.nixfmt
            ];

            # Use the checkout directly, without creating a venv or downloading Python.
            shellHook = ''
              export PYTHONPATH="$PWD/src''${PYTHONPATH:+:$PYTHONPATH}"
              export UV_PYTHON="${pkgs.python314}/bin/python3"
              export UV_PYTHON_DOWNLOADS=never
            '';
          };
        }
      );

      formatter = forAllSystems (system: (pkgsFor system).nixfmt-tree);
    };
}
