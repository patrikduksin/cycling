import pytest

from cycling_devtools import devices
from cycling_devtools.workspace import ROOT

C606 = ROOT / 'packages' / 'firmware' / 'c606'


@pytest.fixture
def c606():
    return devices.parse(C606 / 'device.toml')


def test_partitions_equal_the_table_and_layout_firmware_py_held(c606):
    assert [(p.name, *p.entry) for p in c606.partitions] == [
        ('nvs', 1, 2, 0x9000, 0x4000),
        ('otadata', 1, 0, 0xD000, 0x2000),
        ('phy_init', 1, 1, 0xF000, 0x1000),
        ('coredump', 1, 3, 0x10000, 0x10000),
        ('ota_0', 0, 0x10, 0x20000, 0x73A000),
        ('ota_1', 0, 0x11, 0x760000, 0x73A000),
    ]
    assert c606.flash_size == 0x1000000
    assert c606.image_cap == 0x73A000 - 0x2000 - 0x100000 - 0x2000
    assert c606.owned_tail == (0xD96000, 0x104000)


def test_a_memory_backed_range_is_left_out_of_the_image_cap(tmp_path):
    path = tmp_path / 'device.toml'
    path.write_text(
        (C606 / 'device.toml')
        .read_text()
        .replace(
            'data = { offset = 0xD98000, size = 0x100000, within = "ota_1" }',
            'data = { memory = "psram", size = 0x40000 }',
        )
        .replace(
            'screens = { offset = 0xD96000, size = 0x2000, within = "ota_1" }',
            'screens = { offset = 0xE96000, size = 0x2000, within = "ota_1" }',
        )
    )
    device = devices.parse(path)
    assert [r.region for r in device.flash] == ['screens', 'configuration', 'crash', 'intent']
    assert device.image_cap == 0x73A000 - 0x2000 - 0x2000


def test_a_manifest_missing_a_field_is_refused(tmp_path):
    path = tmp_path / 'device.toml'
    path.write_text((C606 / 'device.toml').read_text().replace('[partitions]', '[spare]'))
    with pytest.raises(devices.ManifestError, match='partitions'):
        devices.parse(path)


def test_the_only_manifest_is_selected_without_a_name(monkeypatch):
    monkeypatch.delenv('CYCLING_DEVICE', raising=False)
    assert devices.selected().name == 'c606'
    with pytest.raises(devices.ManifestError, match='no device manifest'):
        devices.selected('c607')
