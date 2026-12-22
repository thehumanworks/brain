{
  description = "Local task handovers between Claude Code, Codex and Pi";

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
      piSource = nixpkgs.lib.fileset.toSource {
        root = ./.;
        fileset = nixpkgs.lib.fileset.unions [
          ./integrations/pi
          ./tests/pi-hook.mjs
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
          pi = pkgs.runCommand "brain-pi" { } ''
            ${pkgs.nodejs-slim_24}/bin/node --test ${piSource}/tests/pi-hook.mjs
            touch "$out"
          '';
          home-manager = import ./nix/tests/home-manager.nix {
            inherit pkgs brain home-manager;
            module = self.homeManagerModules.default;
          };
          cli = pkgs.runCommand "brain-cli-check" { nativeBuildInputs = [ brain ]; } ''
            export HOME="$TMPDIR/home"
            mkdir -p "$HOME" project
            cd project
            brain --help
            brain install --claude --codex --pi
            brain install --check --claude --codex --pi
            grep -F '${brain}/bin/brain _hook claude' "$HOME/.claude/settings.json"
            grep -F '${brain}/bin/brain _hook codex' "$HOME/.codex/hooks.json"
            test ! -e "$HOME/.codex/config.toml"
            cmp "$HOME/.pi/agent/extensions/brain-brief.ts" ${brain}/share/brain/pi/brain-brief.ts
            for skill in brain-checkpoint brain-resume; do
              cmp "$HOME/.claude/skills/$skill/SKILL.md" "${brain}/share/brain/skills/$skill/SKILL.md"
            done

            # Installing adapters must never opt the current project in.
            if brain install --check --here; then exit 1; fi
            brain install --here
            brain install --check --here
            brain checkpoint cli --goal Test --progress Packaged --next Verify
            brain resume cli --json | grep -F Packaged
            brain uninstall --here --claude --codex --pi
            if brain install --check --here; then exit 1; fi
            if brain install --check --claude --codex --pi; then exit 1; fi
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
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              gitMinimal
              nodejs-slim_24
              jre_headless
              curl
              nixfmt
            ];
          };
        }
      );

      formatter = forAllSystems (system: (pkgsFor system).nixfmt-tree);
    };
}
