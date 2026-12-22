{
  pkgs,
  brain,
  home-manager,
  module,
}:
let
  inherit (pkgs) lib;
  inherit (pkgs.stdenv.hostPlatform) isDarwin;
  hasWatcher = config: config.systemd.user.services ? brain || config.launchd.agents ? brain;
  environment =
    config:
    if isDarwin then
      config.launchd.agents.brain.config.EnvironmentVariables
    else
      config.systemd.user.services.brain.Service.Environment;
  codexPath = value: if isDarwin then { CODEX_HOME = value; } else [ ''"CODEX_HOME=${value}"'' ];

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
      environment.CODEX_HOME = "/home/brain-test/a b/100%/$literal/\"quoted\"";
    };
    systemd.user.startServices = lib.mkIf (!isDarwin) false;
  };
  invalidEnvironment = evaluate {
    programs.brain = {
      enable = true;
      environment."INVALID=NAME" = "value";
    };
  };
  acceptsInterval =
    interval:
    (builtins.tryEval
      (evaluate {
        programs.brain = {
          enable = true;
          pollInterval = interval;
        };
      }).programs.brain.pollInterval
    ).success;

  systemdTests = {
    testNoLaunchAgent = {
      expr = enabled.launchd.agents ? brain;
      expected = false;
    };
    testDefaultCommand = {
      expr = enabled.systemd.user.services.brain.Service.ExecStart;
      expected = [ "${lib.getExe brain} watch --interval 5" ];
    };
    testStartup = {
      expr = enabled.systemd.user.services.brain.Install.WantedBy;
      expected = [ "default.target" ];
    };
    testDefaultActivation = {
      expr = enabled.systemd.user.startServices;
      expected = true;
    };
    testOverrides = {
      expr = {
        installed = builtins.elem replacement customized.home.packages;
        command = customized.systemd.user.services.brain.Service.ExecStart;
        autoStart = customized.systemd.user.startServices;
      };
      expected = {
        installed = true;
        command = [ "${lib.getExe replacement} watch --interval 30" ];
        autoStart = false;
      };
    };
    testEnvironmentQuoting = {
      expr = customized.systemd.user.services.brain.Service.Environment;
      expected = [ ''"CODEX_HOME=/home/brain-test/a b/100%%/$literal/\"quoted\""'' ];
    };
    testOldNameStillWorks = {
      expr = renamed.systemd.user.services.brain.Service.ExecStart;
      expected = [ "${exe} watch --interval 30" ];
    };
  };
  launchdTests = {
    testLaunchAgent = {
      expr = {
        enabled = enabled.launchd.agents.brain.enable;
        systemd = enabled.systemd.user.services ? brain;
        inherit (enabled.launchd.agents.brain.config)
          Label
          ProgramArguments
          RunAtLoad
          KeepAlive
          ThrottleInterval
          ;
      };
      expected = {
        enabled = true;
        systemd = false;
        Label = "local.brain";
        ProgramArguments = [
          exe
          "watch"
          "--interval"
          "5"
        ];
        RunAtLoad = true;
        KeepAlive = true;
        ThrottleInterval = 30;
      };
    };
    testOverrides = {
      expr = {
        installed = builtins.elem replacement customized.home.packages;
        command = customized.launchd.agents.brain.config.ProgramArguments;
        env = environment customized;
      };
      expected = {
        installed = true;
        command = [
          (lib.getExe replacement)
          "watch"
          "--interval"
          "30"
        ];
        env = codexPath "/home/brain-test/a b/100%/$literal/\"quoted\"";
      };
    };
    testOldNameStillWorks = {
      expr = renamed.launchd.agents.brain.config.ProgramArguments;
      expected = [
        exe
        "watch"
        "--interval"
        "30"
      ];
    };
  };
  commonTests = {
    testDisabled = {
      expr = hasWatcher disabled || builtins.elem brain disabled.home.packages;
      expected = false;
    };
    testDefaultPackage = {
      expr = builtins.elem brain enabled.home.packages;
      expected = true;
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
            environment (evaluate {
              programs.brain = {
                enable = true;
                enableCodexIntegration = true;
                environment = overrides;
              };
              home.sessionVariables = {
                CODEX_HOME = "/home/brain-test/default";
                OTHER = "unrelated";
              };
            })
          )
          [
            { }
            { CODEX_HOME = "/home/brain-test/explicit"; }
          ];
      expected = [
        (codexPath "/home/brain-test/default")
        (codexPath "/home/brain-test/explicit")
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
    testInstallHooksUsesTheIndex = {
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
    testIntervalValidation = {
      expr = map acceptsInterval [
        0
        (-1)
        "5"
        1.5
        1
        30
      ];
      expected = [
        false
        false
        false
        false
        true
        true
      ];
    };
  };
  tests = lib.runTests (commonTests // (if isDarwin then launchdTests else systemdTests));
in
assert lib.assertMsg (tests == [ ]) "Home Manager module tests failed: ${builtins.toJSON tests}";
pkgs.runCommand "brain-home-manager-check" { } ''
  mkdir -p "$out"
  ${
    if isDarwin then
      ''
        cp ${enabled.home.activationPackage}/LaunchAgents/local.brain.plist "$out/default.plist"
        cp ${customized.home.activationPackage}/LaunchAgents/local.brain.plist "$out/custom.plist"
        ${pkgs.python314}/bin/python - "$out" <<'PYTEST'
        import pathlib, plistlib, sys
        root = pathlib.Path(sys.argv[1])
        cases = [
            ("default", "${exe} watch --interval 5", {}),
            ("custom", "${lib.getExe replacement} watch --interval 30",
             {"CODEX_HOME": '/home/brain-test/a b/100%/$literal/"quoted"'}),
        ]
        for name, command, env in cases:
            plist = plistlib.loads((root / f"{name}.plist").read_bytes())
            assert plist["Label"] == "local.brain"
            assert command in " ".join(plist["ProgramArguments"])
            assert plist.get("EnvironmentVariables", {}) == env
            assert plist["StandardOutPath"] == plist["StandardErrorPath"] == "/home/brain-test/Library/Logs/brain.log"
            assert plist["ProcessType"] == "Background" and plist["LowPriorityIO"] and plist["Nice"] == 10
        PYTEST
      ''
    else
      ''
        cp ${enabled.xdg.configFile."systemd/user/brain.service".source} "$out/default.service"
        cp ${customized.xdg.configFile."systemd/user/brain.service".source} "$out/custom.service"
        grep -Fx ${lib.escapeShellArg "ExecStart=${lib.getExe brain} watch --interval 5"} "$out/default.service"
        grep -Fx ${lib.escapeShellArg "ExecStart=${lib.getExe replacement} watch --interval 30"} "$out/custom.service"
        grep -Fx 'WantedBy=default.target' "$out/default.service"
      ''
  }

  # brain's step comes after Home Manager's merges into the agents' settings, in the real
  # activation script, and one without those steps still builds.
  activate=${hooksWithAgents.activationPackage}/activate
  test -e ${hooksAlone.activationPackage}/activate
  line() { grep -nF -m1 "$1" "$activate" | cut -d: -f1; }
  ${lib.optionalString isDarwin ''
    test "$(line '"brainLogs"')" -lt "$(line '"setupLaunchAgents"')"
  ''}
  test "$(line '"claudeCodeSettings"')" -lt "$(line 'brainHooks=()')"
  test "$(line '"codexMutableSettings"')" -lt "$(line 'brainHooks=()')"

  # The step itself, as the activation script runs it, in a home of its own.
  export HOME=$PWD/home
  unset CODEX_HOME CLAUDE_CONFIG_DIR PI_CODING_AGENT_DIR BRAIN_DB
  profile=$(sed "s|^/home/brain-test|$HOME|" <<< ${lib.escapeShellArg profileBin})
  mkdir -p "$profile" "$HOME/.claude" "$HOME/.codex" "$HOME/.pi/agent/extensions"
  ln -s ${exe} "$profile/brain"
  # Pi's extension as the `home.file` example in docs/setup.md links it.
  ln -s ${brain}/share/brain/pi/brain-brief.ts "$HOME/.pi/agent/extensions/brain-brief.ts"
  sed "s|/home/brain-test|$HOME|g" ${pkgs.writeText "brain-hooks" (hookStep hooksAlone).data} > hooks.sh
  run() { "$@"; }
  warnEcho() { echo "warning: $*"; }
  set -euo pipefail

  # Pi was the only requested agent. Even with other directories present,
  # resolve its old custom directory and leave everything else untouched.
  sed "s|/home/brain-test|$HOME|g" ${pkgs.writeText "legacy-pi" (hookStep legacyPi).data} > legacy.sh
  source ./legacy.sh
  grep -F "|| \"$profile/brain\";" "$HOME/pi dir/extensions/brain-brief.ts"
  test ! -e "$HOME/.claude/settings.json"
  test ! -e "$HOME/.codex/hooks.json"
  test ! -e "$HOME/.codex/config.toml"
  source ./legacy.sh > unchanged.txt 2>&1
  test ! -s unchanged.txt

  source ./hooks.sh > first.txt 2>&1
  cat first.txt
  grep -Fx 'claude   added the first-prompt hooks in ~/.claude/settings.json' first.txt
  grep -Fx 'codex    added the first-prompt hooks in ~/.codex/hooks.json' first.txt
  if grep '^pi ' first.txt; then exit 1; fi
  test -L "$HOME/.pi/agent/extensions/brain-brief.ts"
  grep -F "\"$profile/brain brief --hook\"" "$HOME/.claude/settings.json"
  grep -F "\"$profile/brain brief --hook\"" "$HOME/.codex/hooks.json"

  source ./hooks.sh > second.txt 2>&1
  test ! -s second.txt

  # A settings file another tool keeps read-only: a warning, and the switch carries on.
  mkdir kept
  echo '{}' > kept/settings.json
  chmod a-w kept kept/settings.json
  ln -sf "$PWD/kept/settings.json" "$HOME/.claude/settings.json"
  source ./hooks.sh > third.txt 2>&1
  cat third.txt
  grep -F 'claude   failed: cannot write ~/.claude/settings.json' third.txt
  grep -F 'warning: brain: a hook is not set up' third.txt
  chmod u+w kept
''
