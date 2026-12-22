{
  pkgs,
  brain,
  home-manager,
  module,
}:
let
  inherit (pkgs) lib;
  hasWatcher =
    config:
    config.systemd.user.services ? brain
    || config.launchd.agents ? brain
    || config.home.activation ? brainLogs;
  configuration =
    extra:
    home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        module
        {
          home.username = "brain-test";
          home.homeDirectory = "/home/brain-test";
          home.stateVersion = "26.05";
        }
        extra
      ];
    };
  evaluate = extra: (configuration extra).config;

  disabled = evaluate { };
  enabled = evaluate { programs.brain.enable = true; };
  # The module's name before 0.2.0.
  renamed = evaluate {
    services.brain = {
      enable = true;
      pollInterval = 30;
    };
  };

  exe = lib.getExe brain;
  # Agents that Home Manager configures, with no settings of the user's own: brain must not
  # make Home Manager take over the files these agents write themselves.
  agents = evaluate {
    programs.brain.enable = true;
    programs.claude-code = {
      enable = true;
      package = null;
    };
    programs.codex = {
      enable = true;
      package = null;
    };
    programs.pi-coding-agent = {
      enable = true;
      package = null;
    };
  };
  targets = config: lib.mapAttrsToList (_: file: file.target) config.home.file;
  legacyFlags = {
    enableClaudeIntegration = "--claude";
    enableCodexIntegration = "--codex";
    enablePiIntegration = "--pi";
  };
  combinations = lib.cartesianProduct (
    lib.mapAttrs (_: _: [
      false
      true
    ]) legacyFlags
  );
  legacyPi = configuration {
    programs.brain = {
      enable = true;
      enablePiIntegration = true;
    };
    programs.pi-coding-agent = {
      enable = true;
      package = null;
      configDir = "/home/brain-test/pi dir";
    };
  };

  withHooks =
    extra:
    configuration {
      imports = [
        {
          programs.brain = {
            enable = true;
            installHooks = true;
          };
        }
        extra
      ];
    };
  # No agent configured by Home Manager: each is chosen by its directory at the switch.
  hooksAlone = withHooks { };
  # Each agent configured, Claude Code and Codex with settings Home Manager merges into theirs.
  hooksWithAgents = withHooks {
    programs.claude-code = {
      enable = true;
      package = null;
      mutableSettings = true;
      settings.theme = "dark";
    };
    programs.codex = {
      enable = true;
      package = null;
      mutableSettings = true;
      settings.model = "gpt-5";
    };
    programs.pi-coding-agent = {
      enable = true;
      package = null;
    };
  };
  hooksWithDb = withHooks { programs.brain.environment.BRAIN_DB = "/home/brain-test/b.db"; };
  hookStep = configuration: configuration.config.home.activation.brainHooks;
  profileBin = "${hooksAlone.config.home.profileDirectory}/bin";
  # The step's text without the store paths' context, which `hasInfix` cannot match against.
  hookText = configuration: builtins.unsafeDiscardStringContext (hookStep configuration).data;
  replacement = pkgs.writeShellScriptBin "brain" "exit 0";
  customized = evaluate {
    programs.brain = {
      enable = true;
      package = replacement;
      pollInterval = 30;
    };
  };
  invalidEnvironment = evaluate {
    programs.brain = {
      enable = true;
      environment."INVALID=NAME" = "value";
    };
  };
  tests = lib.runTests {
    testPackageOnly = {
      expr = {
        disabled = builtins.elem brain disabled.home.packages;
        enabled = builtins.elem brain enabled.home.packages;
        customized = builtins.elem replacement customized.home.packages;
        renamed = builtins.elem brain renamed.home.packages;
        hooks = enabled.home.activation ? brainHooks;
        watcher = lib.any hasWatcher [
          disabled
          enabled
          renamed
          customized
          hooksWithAgents.config
        ];
        deprecated = lib.any (lib.hasInfix "pollInterval") customized.warnings;
      };
      expected = {
        disabled = false;
        enabled = true;
        customized = true;
        renamed = true;
        hooks = false;
        watcher = false;
        deprecated = true;
      };
    };
    testValidAssertions = {
      expr = lib.all (a: a.assertion) enabled.assertions;
      expected = true;
    };
    testInvalidEnvironment = {
      expr = (builtins.tryEval invalidEnvironment.programs.brain.enable).success;
      expected = false;
    };
    testAgentsSettingsAreLeftAlone = {
      expr = {
        files = lib.filter (
          target:
          lib.elem target [
            ".claude/settings.json"
            ".codex/config.toml"
            ".codex/hooks.json"
          ]
          || lib.hasSuffix "brain-brief.ts" target
        ) (targets agents);
        activation = agents.home.activation ? brainHooks;
        claude = agents.programs.claude-code.settings;
        codex = agents.programs.codex.hooks;
      };
      expected = {
        files = [ ];
        activation = false;
        claude = { };
        codex = { };
      };
    };
    # Every previous selection must still activate exactly its original subset.
    testLegacyIntegrations = {
      expr = map (
        choices:
        let
          old = configuration {
            programs.brain = choices // {
              enable = true;
            };
          };
        in
        if old.config.home.activation ? brainHooks then
          lib.mapAttrs (_: flag: lib.hasInfix "brainHooks+=(${flag})" (hookText old)) legacyFlags
        else
          lib.mapAttrs (_: _: false) legacyFlags
      ) combinations;
      expected = combinations;
    };
    testLegacyOptOut = {
      expr =
        map
          (
            extra:
            (evaluate {
              programs.brain = {
                enable = true;
                enableClaudeIntegration = true;
              }
              // extra;
            }).home.activation
              ? brainHooks
          )
          [
            { installHooks = false; }
            { enable = false; }
          ];
      expected = [
        false
        false
      ];
    };
    testLegacyPaths = {
      expr =
        map
          (
            overrides:
            let
              legacy = configuration {
                programs.brain = {
                  enable = true;
                  enableCodexIntegration = true;
                  environment = overrides;
                };
                home.sessionVariables = {
                  CODEX_HOME = "/home/brain-test/default";
                  OTHER = "unrelated";
                };
              };
            in
            (lib.hasInfix "CODEX_HOME=" (hookText legacy))
            && lib.hasInfix (overrides.CODEX_HOME or "/home/brain-test/default") (hookText legacy)
            && !(lib.hasInfix "OTHER=" (hookText legacy))
          )
          [
            { }
            { CODEX_HOME = "/home/brain-test/explicit"; }
          ];
      expected = [
        true
        true
      ];
    };
    testInstallHooksRunsAfterHomeManagersOwnWrites = {
      expr = (hookStep hooksAlone).after;
      expected = [
        "writeBoundary"
        "linkGeneration"
        "installPackages"
        "claudeCodeSettings"
        "codexMutableSettings"
      ];
    };
    testInstallHooksNamesTheProfile = {
      expr = {
        inProfile = lib.hasInfix "PATH=${lib.escapeShellArg profileBin}:" (hookText hooksAlone);
        inStore = lib.hasPrefix builtins.storeDir profileBin;
      };
      expected = {
        inProfile = true;
        inStore = false;
      };
    };
    testInstallHooksTakesConfiguredAgents = {
      expr = map (line: lib.hasInfix line (hookText hooksWithAgents)) [
        "if true; then brainHooks+=(--claude); fi"
        "if true; then brainHooks+=(--codex); fi"
        "if true && ! [[ $(realpath -m ${lib.escapeShellArg "/home/brain-test/.pi/agent/extensions/brain-brief.ts"}) == ${builtins.storeDir}/* ]]; then brainHooks+=(--pi); fi"
      ];
      expected = [
        true
        true
        true
      ];
    };
    testInstallHooksPinsTheDatabase = {
      expr = lib.hasInfix (lib.concatStringsSep " " [
        (lib.escapeShellArg "BRAIN_DB=/home/brain-test/b.db")
        (builtins.unsafeDiscardStringContext exe)
        "--db"
        (lib.escapeShellArg "/home/brain-test/b.db")
      ]) (hookText hooksWithDb);
      expected = true;
    };
    testInstallHooksLeavesAgentsFilesAlone = {
      expr = lib.filter (
        target:
        lib.elem target [
          ".claude/settings.json"
          ".codex/config.toml"
          ".codex/hooks.json"
        ]
        || lib.hasSuffix "brain-brief.ts" target
      ) (targets hooksWithAgents.config);
      expected = [ ];
    };
  };
in
assert lib.assertMsg (tests == [ ]) "Home Manager module tests failed: ${builtins.toJSON tests}";
pkgs.runCommand "brain-home-manager-check" { } ''
  # brain's step comes after Home Manager's merges into the agents' settings, in the real
  # activation script, and one without those steps still builds.
  activate=${hooksWithAgents.activationPackage}/activate
  test -e ${hooksAlone.activationPackage}/activate
  line() { grep -nF -m1 "$1" "$activate" | cut -d: -f1; }
  test "$(line '"claudeCodeSettings"')" -lt "$(line 'brainHooks=()')"
  test "$(line '"codexMutableSettings"')" -lt "$(line 'brainHooks=()')"

  # The step itself, as the activation script runs it, in a home of its own.
  export HOME=$PWD/home
  unset CODEX_HOME CLAUDE_CONFIG_DIR PI_CODING_AGENT_DIR BRAIN_DB
  profile=$(sed "s|^/home/brain-test|$HOME|" <<< ${lib.escapeShellArg profileBin})
  mkdir -p "$profile" "$HOME/.claude" "$HOME/.codex" "$HOME/.pi/agent/extensions"
  ln -s ${exe} "$profile/brain"
  # A declarative home.file link must survive switch and remain unchanged.
  ln -s ${brain}/share/brain/pi/brain-brief.ts "$HOME/.pi/agent/extensions/brain-brief.ts"
  sed "s|/home/brain-test|$HOME|g" ${pkgs.writeText "brain-hooks" (hookStep hooksAlone).data} > hooks.sh
  run() { "$@"; }
  warnEcho() { echo "warning: $*"; }
  set -euo pipefail

  # Pi was the only requested agent. Even with other directories present,
  # resolve its old custom directory and leave everything else untouched.
  sed "s|/home/brain-test|$HOME|g" ${pkgs.writeText "legacy-pi" (hookStep legacyPi).data} > legacy.sh
  source ./legacy.sh
  grep -F "const BRAIN = \"$profile/brain\";" "$HOME/pi dir/extensions/brain-brief.ts"
  test ! -e "$HOME/.claude/settings.json"
  test ! -e "$HOME/.codex/hooks.json"
  test ! -e "$HOME/.codex/config.toml"
  source ./legacy.sh > unchanged.txt 2>&1
  test ! -s unchanged.txt

  source ./hooks.sh > first.txt 2>&1
  cat first.txt
  test -L "$HOME/.pi/agent/extensions/brain-brief.ts"
  grep -F "$profile/brain _hook claude" "$HOME/.claude/settings.json"
  grep -F "$profile/brain _hook codex" "$HOME/.codex/hooks.json"
  test -e "$HOME/.claude/skills/brain-resume/SKILL.md"
  test ! -e "$HOME/.codex/config.toml"
  if "$profile/brain" install --check --here; then exit 1; fi

  source ./hooks.sh > second.txt 2>&1
  test ! -s second.txt

  # A linked settings file stays untouched and the switch carries on.
  echo '{}' > kept.json
  ln -sf "$PWD/kept.json" "$HOME/.claude/settings.json"
  source ./hooks.sh > third.txt 2>&1
  test -L "$HOME/.claude/settings.json"
  grep -Fx '{}' kept.json
  grep -F 'warning: Brain could not install every adapter.' third.txt
  touch "$out"
''
