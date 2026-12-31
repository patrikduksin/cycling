"""Turn the pinned Exact builder's selected sources and libraries into a SwiftBuild project."""

import itertools
import os
import plistlib
import shutil
import sys
from pathlib import Path

project = Path(".exact/build/ios/xtool")
sdk = Path(".exact/sdk")
device = sdk / "target/skelios/device-companion-core-release"
provider = Path("modules/vana/ios")
objects = {}
references = []


def add(isa, **fields):
    key = f"{len(objects) + 1:024X}"
    objects[key] = dict(isa=isa, **fields)
    return key


def configuration(**settings):
    release = add("XCBuildConfiguration", name="Release", buildSettings=settings)
    return add("XCConfigurationList", buildConfigurations=[release],
               defaultConfigurationIsVisible=0, defaultConfigurationName="Release")


def file(path, kind, tree="SOURCE_ROOT"):
    ref = add("PBXFileReference", path=str(path), sourceTree=tree, explicitFileType=kind)
    references.append(ref)
    return ref


def phase(kind, refs):
    return add(f"PBX{kind}BuildPhase", buildActionMask=2147483647,
               files=[add("PBXBuildFile", fileRef=ref) for ref in refs],
               runOnlyForDeploymentPostprocessing=0)


def sources(folder):
    files = [file(p.relative_to(project), "sourcecode.swift")
             for p in sorted((project / folder).glob("*.swift"))]
    if folder == "Host" and os.environ.get("VANA_PREVIEW") == "1":
        files += [file("Preview.swift", "sourcecode.swift"), file("Preview.m", "sourcecode.c.objc")]
    return phase("Sources", files)


def link_inputs(args):
    flags = []
    archives = set()
    for arg, value in itertools.pairwise(args):
        if arg in ("-framework", "-weak_framework") and value != "VanaCore":
            flags.extend([arg, value])
        elif arg.startswith("-l") and arg != "-lLocalVana":
            archive = device / f"lib{arg[2:]}.a"
            if archive.is_file():
                archives.add(archive)
            else:
                flags.append(arg)
    # Exact's link map and object prefix refer to its temporary workspace.
    linker = iter(v for k, v in itertools.pairwise(args) if k == "-Xlinker")
    for value in linker:
        if value in ("-map", "-oso_prefix"):
            next(linker)
        elif value != "-dead_strip":
            flags.extend(["-Xlinker", value])
    archives.update(Path(arg) for arg in args if arg.endswith(".a"))
    return flags, archives


def generate(args, flags):
    info = plistlib.loads((project / "Resources/Info.plist").read_bytes())
    preview = os.environ.get("VANA_PREVIEW") == "1"
    local = file("libLocalVana.a", "archive.ar", "BUILT_PRODUCTS_DIR")
    library = add("PBXNativeTarget", name="LocalVana", productName="LocalVana",
                  productReference=local, productType="com.apple.product-type.library.static",
                  buildPhases=[sources("LocalVana")], dependencies=[], buildRules=[],
                  buildConfigurationList=configuration(
                      PRODUCT_NAME="LocalVana", SWIFT_VERSION="6.0", SKIP_INSTALL="YES",
                      SWIFT_ACTIVE_COMPILATION_CONDITIONS="VANA_PREVIEW" if preview else "",
                      DEFINES_MODULE="YES", SWIFT_INSTALL_OBJC_HEADER="NO"))

    # Both must be link inputs. Linker flags alone leave stale code in the IPA.
    libs = [local, file("Lib/VanaCore.framework", "wrapper.framework")]
    libs.extend(file(p.relative_to(project), "archive.ar") for p in sorted((project / "Lib").glob("*.a")))
    resources = [file(p.relative_to(project), "folder" if p.is_dir() else "file")
                 for p in sorted((project / "Resources").iterdir()) if p.name != "Info.plist"]
    product = file("VANA.app", "wrapper.application", "BUILT_PRODUCTS_DIR")
    app = add("PBXNativeTarget", name="VANA", productName="VANA", productReference=product,
              productType="com.apple.product-type.application", buildRules=[],
              dependencies=[add("PBXTargetDependency", target=library)],
              buildPhases=[sources("Host"), phase("Frameworks", libs), phase("Resources", resources)],
              buildConfigurationList=configuration(
                  PRODUCT_NAME="VANA", SWIFT_VERSION="5.0",
                  # Info.plist names the scene delegate in Exact's Swift module.
                  PRODUCT_MODULE_NAME=args[args.index("-module-name") + 1],
                  TARGETED_DEVICE_FAMILY=",".join(map(str, info["UIDeviceFamily"])),
                  INFOPLIST_FILE="Resources/Info.plist", PRODUCT_BUNDLE_IDENTIFIER=info["CFBundleIdentifier"],
                  SWIFT_OBJC_BRIDGING_HEADER="Includes/Bridge.h",
                  SWIFT_ACTIVE_COMPILATION_CONDITIONS=" ".join(v for k, v in itertools.pairwise(args) if k == "-D"),
                  GCC_PREPROCESSOR_DEFINITIONS=" ".join(v[2:] for k, v in itertools.pairwise(args)
                                                       if k == "-Xcc" and v.startswith("-D")),
                  OTHER_SWIFT_FLAGS="$(inherited) -Xfrontend -disable-reflection-metadata",
                  DEAD_CODE_STRIPPING="YES", OTHER_LDFLAGS=flags))
    group = add("PBXGroup", children=references, sourceTree="<group>")
    root = add("PBXProject", mainGroup=group, targets=[library, app], developmentRegion="en",
               compatibilityVersion="Xcode 14.0", projectDirPath="", projectRoot="", knownRegions=["en"],
               buildConfigurationList=configuration(
                   MODULE_CACHE_DIR=str(Path.home() / ".cache/vana/ios-modules"),
                   SDKROOT="iphoneos", SUPPORTED_PLATFORMS="iphoneos", IPHONEOS_DEPLOYMENT_TARGET=info["MinimumOSVersion"],
                   SWIFT_COMPILATION_MODE="singlefile", SWIFT_OPTIMIZATION_LEVEL="-Osize",
                   DEBUG_INFORMATION_FORMAT="dwarf", CLANG_ENABLE_MODULES="YES",
                   SWIFT_ENABLE_EXPLICIT_MODULES="NO", CODE_SIGNING_ALLOWED="NO",
                   FRAMEWORK_SEARCH_PATHS="$(SRCROOT)/Lib", HEADER_SEARCH_PATHS="$(SRCROOT)/Includes",
                   LIBRARY_SEARCH_PATHS="$(BUILT_PRODUCTS_DIR) $(SRCROOT)/Lib",
                   SWIFT_INCLUDE_PATHS="$(BUILT_PRODUCTS_DIR) $(SRCROOT)/Lib",
                   OTHER_SWIFT_FLAGS="-parse-as-library -Xfrontend -enable-cross-import-overlays -Xfrontend -mergeable-traps"))
    pbx = project / "VANA.xcodeproj"
    scheme = pbx / "xcshareddata/xcschemes/VANA.xcscheme"
    scheme.parent.mkdir(parents=True, exist_ok=True)
    scheme.write_text(f"""<Scheme version="1.3">
  <BuildAction buildImplicitDependencies="YES">
    <BuildActionEntries>
      <BuildActionEntry buildForRunning="YES" buildForArchiving="YES">
        <BuildableReference BuildableIdentifier="primary" BlueprintIdentifier="{app}"
          BuildableName="VANA.app" BlueprintName="VANA" ReferencedContainer="container:VANA.xcodeproj"/>
      </BuildActionEntry>
    </BuildActionEntries>
  </BuildAction>
  <LaunchAction buildConfiguration="Release"/>
  <ArchiveAction buildConfiguration="Release"/>
</Scheme>
""")
    (project / "xtool.yml").write_text("version: 1\nskipLSP: true\n")
    (pbx / "project.pbxproj").write_bytes(plistlib.dumps(
        {"archiveVersion": 1, "classes": {}, "objectVersion": 56, "objects": objects, "rootObject": root}))


def prepare(inputs, bundle):
    args = inputs.read_bytes().decode().rstrip("\0").split("\0")
    for folder in ["Includes", "Host", "LocalVana", "Lib"]:
        (project / folder).mkdir(parents=True)
    for path in [*(sdk / "apple/include").glob("*.h"), *device.glob("*.h")]:
        shutil.copy(path, project / "Includes")
    for source in (Path(arg) for arg in args if arg.endswith(".swift")):
        target = project / "Host" / source.name
        if target.exists():
            sys.exit(f"Duplicate Exact host source {source.name}")
        shutil.copy(source, target)
    for path in [*provider.glob("*.swift"), device / "LocalVanaBindings.swift"]:
        shutil.copy(path, project / "LocalVana")
    flags, archives = link_inputs(args)
    for path in [*archives, *device.glob("Exact*.swiftmodule")]:
        shutil.copy(path, project / "Lib")
    shutil.copytree(bundle, project / "Resources", ignore=shutil.ignore_patterns("VANA"))
    if (bundle / "delivery.json").is_file():
        shutil.copy(device / "linked-expressions.json", project)
    generate(args, flags)


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), Path(sys.argv[2]))
