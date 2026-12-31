{ pkgs }:
let
  arch = if pkgs.stdenv.hostPlatform.isAarch64 then "aarch64" else "x86_64";
  clangVersion = "esp-19.1.2_20250312";
  gccVersion = "14.2.0_20260121";
  clang = pkgs.fetchurl {
    url = "https://github.com/espressif/llvm-project/releases/download/${clangVersion}/clang-${clangVersion}-${arch}-linux-gnu.tar.xz";
    sha256 =
      {
        x86_64 = "8546cd8ac0596835fbe3970d7c8ed6a842713ab948b759525756867f3bc0a5ef";
        aarch64 = "02dcde2e9e71706f36f64a4dc551085eb155d08714aaefc251c05fa5c4e743ae";
      }
      .${arch};
  };
  gcc = pkgs.fetchurl {
    url = "https://github.com/espressif/crosstool-NG/releases/download/esp-${gccVersion}/xtensa-esp-elf-${gccVersion}-${arch}-linux-gnu.tar.xz";
    sha256 =
      {
        x86_64 = "da31f36d79d4e99f24e55a90a71e65d5694714f16199960bf7885724b706a48c";
        aarch64 = "80ae10ce3d6c02e8c06213f03cac343c4ef6f0fbd89f28530b918f7a1006f1eb";
      }
      .${arch};
  };
  tools = pkgs.stdenv.mkDerivation {
    pname = "blood-esp-tools";
    version = gccVersion;
    dontUnpack = true;
    dontStrip = true;
    dontPatchELF = true;
    nativeBuildInputs = [ pkgs.autoPatchelfHook ];
    buildInputs = with pkgs; [
      stdenv.cc.cc.lib
      zlib
      zstd
      ncurses
    ];
    installPhase = ''
      mkdir -p "$out"
      tar xf ${gcc} -C "$out" --strip-components=1
      tar xf ${clang} -C "$out" esp-clang/bin/clang{,-19} \
        esp-clang/bin/llvm-{ar,nm,objcopy,ranlib} esp-clang/lib/clang/19/include \
        esp-clang/lib/clang-runtimes/xtensa-esp-unknown-elf/esp32s3/lib/libclang_rt.builtins.a
    '';
  };
  rom = pkgs.fetchurl {
    url = "https://github.com/espressif/esp-rom-elfs/releases/download/20260528/esp-rom-elfs-20260528.tar.gz";
    sha256 = "caa463d3cbef2430a5a35847c1d9f2f152403b17a802050927ff60c8da54fe46";
  };
  idf = pkgs.fetchFromGitHub {
    owner = "espressif";
    repo = "esp-idf";
    rev = "880a203ae603d08a94d06aa01e0d6761958e5e9e";
    fetchSubmodules = true;
    hash = "sha256-BmwOonYVbRkqqG8LmgxG52xlyAC3NWfBC9fNtbIDcec=";
  };
  python = pkgs.python3.withPackages (
    p: with p; [
      (buildPythonPackage rec {
        pname = "esp_idf_kconfig";
        version = "2.6.0";
        pyproject = true;
        src = pkgs.fetchPypi {
          inherit pname version;
          sha256 = "09e6ec5cde528fe5778c7b46cf1f3809340af9b81d367ab258d0f0c241d61d57";
        };
        build-system = [ setuptools ];
      })
      (toPythonModule pkgs.esptool)
      click
      esp-idf-size
      packaging
      pyelftools
      pyparsing
    ]
  );
in
{
  packages = [
    tools
    python
    pkgs.ccache
    pkgs.cmake
    pkgs.ninja
  ];
  env = {
    IDF_PATH = "${idf}";
    ESP_ROM_ELF_DIR = pkgs.runCommand "esp-rom-elfs" { } ''
      mkdir "$out"
      tar xf ${rom} -C "$out"
    '';
    ESP_CLANG = "${tools}/esp-clang/bin";
  };
}
