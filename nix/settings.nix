{ lib }:
let
  inherit (lib) mkOption types;
  between =
    minimum: maximum: types.addCheck types.number (value: value >= minimum && value <= maximum);
  setting =
    type: applicationDefault: description:
    mkOption {
      type = types.nullOr type;
      default = null;
      description =
        description
        + " Unset values inherit lower layers. Application default: ${builtins.toJSON applicationDefault}.";
    };
  section =
    options:
    mkOption {
      type = types.submodule { inherit options; };
      default = { };
    };
  xdgDirectory = types.addCheck types.str (
    value:
    let
      parsed = builtins.match "(xdg-pictures|xdg-documents|xdg-download|xdg-desktop):(.*)" value;
      suffix = if parsed == null then "" else builtins.elemAt parsed 1;
    in
    parsed != null
    && lib.all (part: part != "" && part != "." && part != "..") (lib.splitString "/" suffix)
    && !(lib.any (character: lib.hasInfix character suffix) [
      "\\"
      "$"
      "`"
      "~"
    ])
  );
  pngFilename = types.addCheck types.str (
    value:
    let
      withoutPlaceholders = lib.replaceStrings [ "{date}" "{time}" ] [ "" "" ] value;
    in
    builtins.stringLength value <= 255
    && lib.hasSuffix ".png" (lib.toLower value)
    && !(lib.any (character: lib.hasInfix character value) [
      "/"
      "\\"
      "$"
      "`"
    ])
    && !(lib.hasInfix "{" withoutPlaceholders)
    && !(lib.hasInfix "}" withoutPlaceholders)
  );
  prune =
    attrs:
    lib.filterAttrs (_: value: value != null && value != { }) (
      lib.mapAttrs (_: value: if builtins.isAttrs value then prune value else value) attrs
    );
in
{
  settingsType = types.submodule {
    options = {
      globalShortcuts = section {
        pinClipboard = setting (types.listOf types.str) [ ] "Pin an image from the clipboard.";
        toggleVisibility = setting (types.listOf types.str) [ ] "Show or hide all pins.";
        restoreInteraction =
          setting (types.listOf types.str) [ ]
            "Restore interaction with click-through pins.";
      };
      pin = section {
        default_opacity =
          setting (between 0.01 1.0) 1.0
            "Initial pin opacity; must be at least minimum_opacity.";
        minimum_opacity = setting (between 0.01 1.0) 0.1 "Minimum opacity allowed by pin controls.";
        minimum_scale = setting (between 0.01 1.0) 0.1 "Minimum pin zoom factor.";
        maximum_scale =
          setting (between 0.01 32.0) 8.0
            "Maximum pin zoom factor; must be at least minimum_scale.";
        wheel_factor = setting (between 1.001 4.0) 1.1 "Multiplicative zoom step for Ctrl+wheel.";
        maximum_count = setting (types.ints.between 1 1000) 20 "Maximum number of simultaneous pins.";
      };
      save = section {
        directory =
          setting xdgDirectory "xdg-pictures:Rolling Pin/{year}/{month}/{day}"
            "Save directory with an explicit xdg-pictures, xdg-documents, xdg-download or xdg-desktop root.";
        filename =
          setting pngFilename "Pin_{date}_{time}.png"
            "PNG basename template supporting {date} and {time}.";
        create_directory = setting types.bool true "Create the save directory when needed.";
        file_mode =
          setting (types.strMatching "0[0246]{3}") "0600"
            "Four-digit octal file mode without executable bits.";
      };
      limits = section {
        maximum_image_megapixels =
          setting (types.ints.between 1 16384) 128
            "Maximum decoded image area in megapixels.";
        maximum_image_dimension =
          setting (types.ints.between 1 1000000) 65535
            "Maximum decoded image width or height in pixels.";
        maximum_image_memory_mib =
          setting (types.ints.between 1 1048576) 1024
            "Shared tracked image memory budget in MiB.";
      };
    };
  };
  toToml =
    settings:
    {
      schema_version = 1;
    }
    // prune (
      (builtins.removeAttrs settings [ "globalShortcuts" ])
      // {
        global_shortcuts = {
          pin_clipboard = settings.globalShortcuts.pinClipboard;
          toggle_visibility = settings.globalShortcuts.toggleVisibility;
          restore_interaction = settings.globalShortcuts.restoreInteraction;
        };
      }
    );
  settingsAssertions = settings: [
    {
      assertion =
        settings.pin.default_opacity == null
        || settings.pin.minimum_opacity == null
        || settings.pin.default_opacity >= settings.pin.minimum_opacity;
      message = "services.rolling-pin.settings.pin.default_opacity must be at least minimum_opacity.";
    }
    {
      assertion =
        settings.pin.maximum_scale == null
        || settings.pin.minimum_scale == null
        || settings.pin.maximum_scale >= settings.pin.minimum_scale;
      message = "services.rolling-pin.settings.pin.maximum_scale must be at least minimum_scale.";
    }
  ];
}
