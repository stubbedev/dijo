# nixpkgs' fetchurl with the patience of ci/fetch-pinned.sh: its own three retries are over in seven
# seconds, less than GitHub answers 503 for at times, and one missing file fails the whole build.
pkgs: args:
pkgs.fetchurl (
  args
  // {
    curlOptsList = [
      "--retry"
      (import ./pinned.nix pkgs.lib ./fetch.env).FETCH_RETRIES
    ];
  }
)
