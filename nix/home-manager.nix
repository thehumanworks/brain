{ brainPackages }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.brain;
  inherit (pkgs.stdenv.hostPlatform) isLinux isDarwin;
  command = [
    (lib.getExe cfg.package)
    "watch"
    "--interval"
    (toString cfg.pollInterval)
  ];
  log = "${home}/Library/Logs/brain.log";
  # Environment= uses systemd quoting, not shell quoting. Escape specifiers,
  # but leave $ literal (unlike ExecStart=, Environment= does not expand it).
  quoteEnvironment = value: builtins.toJSON (lib.replaceStrings [ "%" ] [ "%%" ] value);

  # The agents `installHooks` sets up: those Home Manager configures, and those whose directory
  # exists at the switch, as bare `brain install` would choose them.
  home = config.home.homeDirectory;
  # Keep previous selections without taking ownership of any agent settings.
  legacyOption = lib.mkOption {
    type = lib.types.bool;
    default = false;
    visible = false;
    description = "Include this agent in Brain's hook installation.";
  };
  selected = lib.filter (agent: agent.selected) agents;
  # Older integrations followed the directories of their Home Manager modules.
  # Reuse only these absolute paths. Explicit Brain settings always win.
  paths =
    lib.optionalAttrs (selected != [ ]) (
      lib.filterAttrs (
        name: value:
        lib.elem name (map (agent: agent.variable) selected)
        && builtins.isString value
        && lib.hasPrefix "/" value
      ) config.home.sessionVariables
    )
    // cfg.environment;
  agents = [
    {
      flag = "--claude";
      selected = cfg.enableClaudeIntegration;
      variable = "CLAUDE_CONFIG_DIR";
      module = "claude-code";
      dir = paths.CLAUDE_CONFIG_DIR or "${home}/.claude";
    }
    {
      flag = "--codex";
      selected = cfg.enableCodexIntegration;
      variable = "CODEX_HOME";
      module = "codex";
      dir = paths.CODEX_HOME or "${home}/.codex";
    }
    rec {
      flag = "--pi";
      selected = cfg.enablePiIntegration;
      variable = "PI_CODING_AGENT_DIR";
      module = "pi-coding-agent";
      dir = paths.PI_CODING_AGENT_DIR or "${home}/.pi/agent";
      # `brain install` replaces a link to the extension with a file, so one that Home Manager
      # links (the `home.file` example in docs/setup.md) stays under Home Manager control.
      unless = "[[ $(realpath -m ${lib.escapeShellArg "${dir}/extensions/brain-brief.ts"}) == ${builtins.storeDir}/* ]]";
    }
  ];
  chooseAgent =
    agent:
    let
      used =
        if agent.selected || (config.programs.${agent.module}.enable or false) then
          "true"
        else
          "[[ -d ${lib.escapeShellArg agent.dir} ]]";
      unless = lib.optionalString (agent ? unless) " && ! ${agent.unless}";
    in
    "if ${used}${unless}; then brainHooks+=(${agent.flag}); fi";
  # The hooks name the profile's `brain`, which updates leave in place, rather than the store
  # path: Codex would ask to trust the hook again after every update.
  profileBin = lib.escapeShellArg "${config.home.profileDirectory}/bin";
  environment = lib.escapeShellArgs (lib.mapAttrsToList (name: value: "${name}=${value}") paths);
  index = lib.optionalString (
    cfg.environment ? BRAIN_DB
  ) "--db ${lib.escapeShellArg cfg.environment.BRAIN_DB}";
  installHooks = ''
    brainHooks=()
    ${lib.concatMapStringsSep "\n" chooseAgent (if selected == [ ] then agents else selected)}
    if (( ''${#brainHooks[@]} )); then
      run env PATH=${profileBin}:"$PATH" ${environment} ${lib.getExe cfg.package} ${index} \
        install --quiet "''${brainHooks[@]}" \
        || warnEcho "brain: a hook is not set up, as said above; \`brain install --check\` shows them all"
    fi
    unset brainHooks
  '';
in
{
  imports =
    map
      (
        name:
        lib.mkRenamedOptionModule
          [
            "services"
            "brain"
            name
          ]
          [
            "programs"
            "brain"
            name
          ]
      )
      [
        "enable"
        "package"
        "pollInterval"
        "environment"
      ];

  options.programs.brain = {
    enableClaudeIntegration = legacyOption;
    enableCodexIntegration = legacyOption;
    enablePiIntegration = legacyOption;

    enable = lib.mkEnableOption "brain, with continuous indexing of local agent conversation history";

    package = lib.mkOption {
      type = lib.types.package;
      # Intel Macs need a nixpkgs that still supports the host, such as 26.05.
      default =
        brainPackages.${pkgs.stdenv.hostPlatform.system}.default or (pkgs.callPackage ./package.nix { });
      defaultText = "Brain’s flake package, built with the host’s nixpkgs if the flake lacks this platform";
      description = "The brain package to install and run.";
    };

    pollInterval = lib.mkOption {
      type = lib.types.ints.positive;
      default = 5;
      example = 30;
      description = ''
        Seconds between transcript scans and incremental index updates.
        A scan runs immediately on startup. Scans never overlap; if a scan
        takes longer than this interval, the next starts when it finishes.
        This does not delete or rebuild the index from scratch.
      '';
    };

    environment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        CODEX_HOME = "/home/alice/custom-codex";
        BRAIN_DB = "/home/alice/.local/share/brain/index.db";
      };
      description = ''
        Environment variables for the watcher, such as CLAUDE_CONFIG_DIR,
        CODEX_HOME, PI_CODING_AGENT_DIR, or BRAIN_DB. Use absolute paths;
        shell variables and tilde are not expanded. Values are stored in the
        Nix store and must not contain secrets. `installHooks` uses them too.
      '';
    };

    installHooks = lib.mkOption {
      type = lib.types.bool;
      default = selected != [ ];
      defaultText = lib.literalExpression "enableClaudeIntegration || enableCodexIntegration || enablePiIntegration";
      example = true;
      description = ''
        Run `brain install` at every switch for Claude Code, Codex and Pi. If an
        existing configuration selects individual agents, only those agents get hooks.
        Otherwise Brain detects agents configured by Home Manager or present on disk.
        The installer merges hooks into writable settings and uses the stable profile
        path. An explicit `false` skips installation in either case.

        A settings file Home Manager links from the store cannot be changed: the switch carries
        on with a warning. Declare the hook in Nix (see Brain's docs/setup.md). Turning
        this off leaves the hooks in place; `brain uninstall --claude --codex --pi` removes them.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = isLinux || isDarwin;
        message = "programs.brain requires Linux or macOS.";
      }
      {
        assertion = lib.all (name: builtins.match "[A-Za-z_][A-Za-z0-9_]*" name != null) (
          builtins.attrNames cfg.environment
        );
        message = "programs.brain.environment must use valid environment variable names.";
      }
    ];

    home.packages = [ cfg.package ];

    # After Home Manager has linked its files, put `brain` in the profile and merged its own
    # declarations into the agents' mutable settings, which would otherwise replace the
    # lists that hold brain's hooks. Entries named here that are not there are left
    # out of the order.
    home.activation.brainHooks = lib.mkIf cfg.installHooks (
      lib.hm.dag.entryAfter [
        "writeBoundary"
        "linkGeneration"
        "installPackages"
        "claudeCodeSettings"
        "codexMutableSettings"
      ] installHooks
    );

    systemd.user.startServices = lib.mkIf isLinux (lib.mkDefault "sd-switch");
    systemd.user.services.brain = lib.mkIf isLinux {
      Unit.Description = "Index Claude Code, Codex and Pi conversation history";
      Service = {
        ExecStart = lib.concatStringsSep " " command;
        Environment = lib.mapAttrsToList (name: value: quoteEnvironment "${name}=${value}") paths;
        Restart = "always";
        RestartSec = 30;
        Nice = 10;
        IOSchedulingClass = "idle";
      };
      Install.WantedBy = [ "default.target" ];
    };

    # launchd opens the log before starting the watcher, even on first login.
    home.activation.brainLogs = lib.mkIf isDarwin (
      lib.hm.dag.entryBetween [ "setupLaunchAgents" ] [ "writeBoundary" ] ''
        run mkdir -p ${lib.escapeShellArg (builtins.dirOf log)}
      ''
    );
    launchd.agents.brain = lib.mkIf isDarwin {
      enable = true;
      config = {
        # Match the CLI so `brain service status` sees the managed job.
        Label = "local.brain";
        ProgramArguments = command;
        EnvironmentVariables = lib.mkIf (paths != { }) paths;
        RunAtLoad = true;
        KeepAlive = true;
        ThrottleInterval = 30;
        ProcessType = "Background";
        Nice = 10;
        LowPriorityIO = true;
        StandardOutPath = log;
        StandardErrorPath = log;
      };
    };
  };
}
