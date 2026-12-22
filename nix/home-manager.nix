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
      # A declarative Pi link stays under Home Manager control.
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
  # Keep the command stable across upgrades so Codex can retain hook trust.
  profileBin = lib.escapeShellArg "${config.home.profileDirectory}/bin";
  environment = lib.escapeShellArgs (lib.mapAttrsToList (name: value: "${name}=${value}") paths);
  database = lib.optionalString (
    cfg.environment ? BRAIN_DB
  ) "--db ${lib.escapeShellArg cfg.environment.BRAIN_DB}";
  installHooks = ''
    brainHooks=()
    ${lib.concatMapStringsSep "\n" chooseAgent (if selected == [ ] then agents else selected)}
    if (( ''${#brainHooks[@]} )); then
      run env PATH=${profileBin}:"$PATH" ${environment} ${lib.getExe cfg.package} ${database} \
        install --quiet "''${brainHooks[@]}" \
        || warnEcho "Brain could not install every adapter. Run \`brain install --check\` for details."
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

    enable = lib.mkEnableOption "Brain local task handovers";

    package = lib.mkOption {
      type = lib.types.package;
      # Intel Macs need a nixpkgs that still supports the host, such as 26.05.
      default =
        brainPackages.${pkgs.stdenv.hostPlatform.system}.default or (pkgs.callPackage ./package.nix { });
      defaultText = "Brain’s flake package, built with the host’s nixpkgs if the flake lacks this platform";
      description = "The brain package to install and run.";
    };

    # Accept old configurations during migration without starting a service.
    pollInterval = lib.mkOption {
      type = lib.types.nullOr lib.types.ints.positive;
      default = null;
      visible = false;
      description = "Deprecated. Brain no longer polls transcripts.";
    };

    environment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        CODEX_HOME = "/home/alice/custom-codex";
        BRAIN_DB = "/home/alice/.local/share/brain/index.db";
      };
      description = ''
        Variables passed to the adapter installer, such as CLAUDE_CONFIG_DIR,
        CODEX_HOME, PI_CODING_AGENT_DIR, or BRAIN_DB. Use absolute paths.
        These values enter the Nix store. Keep secrets out of them.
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

        No project is enrolled. Run `brain install --here` in each project to opt in.
        Linked settings stay untouched and the switch continues with a warning.
        Disabling this leaves adapters in place. To remove them, run
        `brain uninstall --claude --codex --pi`.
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

    # Wait for the profile link and Home Manager's mutable settings merges.
    # An earlier merge could be overwritten by the agent modules.
    home.activation.brainHooks = lib.mkIf cfg.installHooks (
      lib.hm.dag.entryAfter [
        "writeBoundary"
        "linkGeneration"
        "installPackages"
        "claudeCodeSettings"
        "codexMutableSettings"
      ] installHooks
    );

    warnings = lib.optional (
      cfg.pollInterval != null
    ) "Remove programs.brain.pollInterval. Brain no longer runs a background watcher.";
  };
}
