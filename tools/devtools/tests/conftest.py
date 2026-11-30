import subprocess

import pytest

from cycling_devtools import build_hash, tree


@pytest.fixture
def archive():
    """Archive a build of `root`'s working tree as tools/firmware-build does, and return its name and state.

    The Rust side's tests (tools/firmware-build/tests/hash.rs) hold the listing's format; this writes the same one
    for the tools that read archived builds."""

    def archived(root, scope='tree', features='', vana='', toolchain='rustc 1.100.0'):
        built = tree.tree_hash(root)
        lines = [f'tree {built}'] if scope == 'tree' else []
        lines += [f'source {path} {object_id}' for path, object_id in build_hash.sources(root, built).items()]
        lines += [
            f'features {",".join(build_hash.cargo_feature_names(features.split(",")))}',
            f'vana-features {",".join(build_hash.cargo_feature_names(vana.split(",")))}',
            f'toolchain {toolchain}',
        ]
        text = ''.join(f'{line}\n' for line in lines)
        name = build_hash.digest(text)
        dirty = built != tree.git('rev-parse', 'HEAD^{tree}', cwd=root)
        directory = build_hash.builds_dir(root) / name
        if not directory.is_dir():
            directory.mkdir(parents=True)
            commit = tree.git('rev-parse', 'HEAD', cwd=root)
            (directory / 'listing').write_text(text)
            (directory / 'commit').write_text(f'{commit}\n')
            if dirty:
                patch = subprocess.run(
                    ['git', 'diff', '--binary', commit, built], cwd=root, check=True, capture_output=True
                )
                (directory / 'diff.patch').write_bytes(patch.stdout)
        return name, 'dirty' if dirty else 'clean'

    return archived
