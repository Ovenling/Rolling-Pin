{
  runCommand,
  browserExtensions,
}:
let
  slug = (builtins.fromTOML (builtins.readFile ../browser-extension/package.toml)).slug;
  identity = builtins.fromJSON (builtins.readFile ../packaging/browser/identity.json);
in
runCommand "firefox-extension-rolling-pin" { } ''
  src=${browserExtensions}/share/rolling-pin/browser-extensions
  dst="$out/share/rolling-pin/firefox"
  mkdir -p "$dst"
  cp -r "$src/firefox" "$dst/extension"
  cp "$src/${slug}-firefox.zip" "$dst/${identity.host}.xpi"
''
