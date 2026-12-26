{
  appimageTools,
  fetchurl,
  stdenv,
}:
let
  version = "2.0.0-beta.5";
  arch = stdenv.hostPlatform.uname.processor;
  hashes = {
    x86_64 = "sha256-QPPglXSRIlRIbD8nRWYYQJ58swWxmX5Z3b4JtPQvFLk=";
    aarch64 = "sha256-cHjFHY5V/ELfQGYJYIppzX9gmcSFrf0dYpISLTMbyhE=";
  };
  app = {
    pname = "xtool";
    inherit version;
    src = fetchurl {
      url = "https://github.com/xtool-org/xtool/releases/download/${version}/xtool-${arch}.AppImage";
      hash = hashes.${arch};
    };
  };
  extracted = appimageTools.extract app;
in
appimageTools.wrapType2 (
  app
  // {
    extraInstallCommands = ''
      ln -s ${extracted}/usr/bin/xtool_XToolSupport.bundle/darwin-toolchain/bin/ld64.lld "$out/bin/ld64.lld"
    '';
  }
)
