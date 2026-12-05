# Restricts a source tree to the given top-level roots. Parent directories of
# allow-listed paths must stay traversable; cleanSourceWith prunes a directory
# whose filter returns false.
{
  lib,
  root,
}:
name: roots:
lib.cleanSourceWith {
  inherit name;
  src = root;
  filter =
    path: _:
    let
      relative = lib.removePrefix "${toString root}/" (toString path);
    in
    builtins.any (
      allowed:
      relative == allowed || lib.hasPrefix "${allowed}/" relative || lib.hasPrefix "${relative}/" allowed
    ) roots;
}
