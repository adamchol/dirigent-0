# The official native CLI. Our nixpkgs still has 0.39.1, which races on close/reopen.
{ pkgs }:
let
  platform =
    {
      x86_64-linux = {
        arch = "x64";
        hash = "sha256-b5S0njOT5B1Mc1XcpGHQ1lCt2/OtzB3cqKmvM16+BPY=";
      };
      aarch64-linux = {
        arch = "arm64";
        hash = "sha256-rja+7j1gIjH8uRD2aYnkt8J/4aX4RVvSGRkp/EdgbxM=";
      };
    }
    .${pkgs.stdenv.hostPlatform.system};
  package = "cli-linux-${platform.arch}-gnu";
  cli = pkgs.stdenv.mkDerivation rec {
    pname = "agent-browser";
    version = "0.45.0";
    src = pkgs.fetchurl {
      url = "https://registry.npmjs.org/@agent-browser/${package}/-/${package}-${version}.tgz";
      inherit (platform) hash;
    };
    nativeBuildInputs = [ pkgs.autoPatchelfHook ];
    buildInputs = [ pkgs.stdenv.cc.cc.lib ];
    installPhase = "install -Dm755 bin/agent-browser $out/bin/agent-browser";
  };
in
# Don't hand the shell's session secrets to the long-lived daemon or Chromium.
pkgs.writeShellScriptBin "agent-browser" ''
  home="''${AGENT_BROWSER_SOCKET_DIR:-$HOME/.agent-browser}/home"
  ${pkgs.coreutils}/bin/mkdir -p -m700 "$home"
  exec ${pkgs.coreutils}/bin/env -i HOME="$home" PATH="$PATH" LANG=C.UTF-8 \
    AGENT_BROWSER_EXECUTABLE_PATH=${pkgs.chromium}/bin/chromium \
    AGENT_BROWSER_SESSION="''${AGENT_BROWSER_SESSION:-default}" \
    AGENT_BROWSER_SOCKET_DIR="''${AGENT_BROWSER_SOCKET_DIR:-$HOME/.agent-browser}" \
    AGENT_BROWSER_SCREENSHOT_DIR="''${AGENT_BROWSER_SCREENSHOT_DIR:-$home}" \
    AGENT_BROWSER_DOWNLOAD_PATH="''${AGENT_BROWSER_DOWNLOAD_PATH:-$home}" \
    AGENT_BROWSER_NO_VERSION_CHECK=1 \
    ${cli}/bin/agent-browser "$@"
''
