{
  stdenv,
  fetchFromGitHub,
  fetchurl,
  patchelf,
  clang,
  lld,
  llvm,
}:
let
  arch = if stdenv.hostPlatform.isAarch64 then "arm64" else "x86_64";
  seed = fetchurl {
    url = "https://github.com/anomalyco/blood/releases/download/v0.0.28/blood-0.0.28-linux-${arch}.tar.gz";
    sha256 =
      {
        x86_64 = "6722f48ec0407017595c0539682077132385607710f1657e3766884a6483365b";
        arm64 = "657610f36a2c0b04148a651f2f1308f58ef304e11f2991a4b7e0ad2207db1bce";
      }
      .${arch};
  };
in
stdenv.mkDerivation {
  pname = "blood-xtensa";
  version = "0.0.28-61ec1b7";
  src = fetchFromGitHub {
    owner = "adonm";
    repo = "blood";
    rev = "61ec1b7604b6f75bbda4e15e846700a5d94242ac";
    hash = "sha256-sm0mcHrmonL8TvpAp7+zeG/nIQaGbQ6EMl7ty/YLLZ0=";
  };
  nativeBuildInputs = [
    patchelf
    clang
    lld
    llvm
  ];
  installPhase = ''
    export HOME="$TMPDIR" BLOOD_CPU=generic
    mkdir -p "$TMPDIR/seed" "$out/bin"
    tar xf ${seed} -C "$TMPDIR/seed"
    patchelf --set-interpreter "$(cat "$NIX_CC/nix-support/dynamic-linker")" \
      --set-rpath ${stdenv.cc.libc}/lib "$TMPDIR/seed/blood"
    "$TMPDIR/seed/blood" build --release blood.drive.main -o "$out/bin/blood"
    "$out/bin/blood" build --std-store "$out/bin/std-store"
    cp -r "$TMPDIR/seed/share" "$out/bin/"
  '';
  # Blood seals its executable digest into the standard library store.
  dontPatchELF = true;
  dontStrip = true;
}
