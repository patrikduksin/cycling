import subprocess

import pytest

from cycling_devtools import build_hash


def git(cwd, *args):
    return subprocess.run(['git', *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def commit(repo, message):
    git(repo, 'add', '-A')
    git(repo, '-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '-m', message)


@pytest.fixture
def repo(tmp_path):
    root = tmp_path / 'repo'
    (root / 'apps').mkdir(parents=True)
    (root / 'tools' / 'simulator').mkdir(parents=True)
    (root / 'tools' / 'simulator' / 'build-sources').write_text('apps\nCargo.lock\n')
    (root / 'apps' / 'app.rs').write_text('fn main() {}\n')
    (root / 'Cargo.lock').write_text('version = 4\n')
    (root / 'notes.md').write_text('notes\n')
    (root / '.gitignore').write_text('/.local/\n*.tmp\n')
    git(root, 'init', '-q', '-b', 'main')
    commit(root, 'first')
    return root


@pytest.fixture
def build(repo, archive):
    def built(root=repo, scope='tree', features='', vana=''):
        return archive(root, scope, features, vana)

    return built


@pytest.fixture
def cli(repo, capsys):
    def run(*args):
        status = build_hash.main(['--root', str(repo), *args])
        return status, capsys.readouterr().out.strip()

    return run


def test_relate_names_the_firmware_and_simulator_builds_of_one_tree_same_sources(build, cli):
    firmware, _ = build(features='scripted-gnss')
    simulator, _ = build(scope='sources', features='live,default')
    assert cli('relate', firmware, firmware) == (0, 'same')
    assert cli('relate', firmware, simulator) == (0, 'same-sources')
    assert cli('relate', simulator, firmware) == (0, 'same-sources')


def test_relate_tells_other_sources_and_a_planted_bug_apart(repo, build, cli):
    clean, _ = build(scope='sources')
    planted, _ = build(scope='sources', vana='planted-bug')
    assert cli('relate', clean, planted) == (0, 'other')
    (repo / 'apps' / 'app.rs').write_text('fn main() { edited }\n')
    edited, _ = build(scope='sources')
    assert cli('relate', clean, edited) == (0, 'other')


def test_relate_is_unknown_without_both_archived_listings(repo, build, cli):
    built, _ = build()
    missing = 'f' * 40
    assert cli('relate', built, missing) == (0, f'unknown build {missing[:12]} has no archived sources on this machine')
    old = repo / '.local' / 'builds' / ('e' * 40)
    old.mkdir()
    (old / 'listing').write_text('tree 0123\nfeatures \n')
    assert cli('relate', built, old.name)[1].startswith('unknown build eeeeeeeeeeee')


def test_built_from_holds_only_for_a_build_of_the_revisions_sources(repo, build, cli):
    clean, _ = build(scope='sources')
    assert cli('built-from', clean, 'HEAD')[0] == 0
    (repo / 'notes.md').write_text('edited\n')
    assert cli('built-from', build(scope='sources')[0], 'HEAD')[0] == 0, 'outside the sources'
    (repo / 'apps' / 'app.rs').write_text('fn main() { edited }\n')
    edited, _ = build(scope='sources')
    assert cli('built-from', edited, 'HEAD')[0] == 1
    commit(repo, 'edited')
    assert cli('built-from', edited, 'HEAD')[0] == 0
    assert cli('built-from', 'f' * 40, 'HEAD')[0] == 1


def test_listing_prints_what_a_build_archived(repo, build, cli):
    name, _ = build()
    assert cli('listing', name) == (0, (repo / '.local' / 'builds' / name / 'listing').read_text().strip())
    assert cli('listing', 'f' * 40)[0] == 1
