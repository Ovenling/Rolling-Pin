let
  identity = builtins.fromJSON (builtins.readFile ../packaging/browser/identity.json);
  name = identity.host;
in
{
  relativePath = "lib/mozilla/native-messaging-hosts/${name}.json";
  homePath = ".mozilla/native-messaging-hosts/${name}.json";
  manifest = path: {
    inherit name path;
    description = "Pin with Rolling Pin";
    type = "stdio";
    allowed_extensions = [ identity.firefoxId ];
  };
}
