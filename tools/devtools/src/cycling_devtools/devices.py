"""The flash layout the bridged firmware tasks read from devices/<name>/device.toml.

`--device <name>` (CYCLING_DEVICE) selects the manifest; it may be left out
while exactly one exists. tools/firmware-build validates every manifest on each
build, so this reads only the fields flashing needs.
"""

import os
import tomllib
from dataclasses import dataclass

from cycling_devtools.workspace import ROOT

DEVICES = ROOT / 'devices'
ERASE_SECTOR = 0x1000
PARTITION_TYPES = {
    'app': (0x00, {'factory': 0x00, 'ota_0': 0x10, 'ota_1': 0x11}),
    'data': (0x01, {'ota': 0x00, 'phy': 0x01, 'nvs': 0x02, 'coredump': 0x03}),
}


class ManifestError(ValueError):
    pass


@dataclass(frozen=True)
class Partition:
    name: str
    type: str
    subtype: str
    offset: int
    size: int

    @property
    def end(self):
        return self.offset + self.size

    @property
    def entry(self):
        kind, subtypes = PARTITION_TYPES[self.type]
        return kind, subtypes[self.subtype], self.offset, self.size


@dataclass(frozen=True)
class Owned:
    """A flash-backed owned range; memory-backed ones never reach flash."""

    region: str
    offset: int
    size: int
    within: str

    @property
    def end(self):
        return self.offset + self.size


@dataclass(frozen=True)
class Device:
    name: str
    package: str
    flash_size: int
    partition_table: int
    partitions: tuple[Partition, ...]
    flash: tuple[Owned, ...]

    def partition(self, name):
        return next(p for p in self.partitions if p.name == name)

    @property
    def slots(self):
        return tuple(p for p in self.partitions if p.type == 'app')

    @property
    def image_cap(self):
        room = [p.size for p in self.slots]
        for slot in self.slots:
            room += [r.offset - slot.offset for r in self.flash if r.within == slot.name]
        return min(room)

    @property
    def owned_tail(self):
        inside = [r for r in self.flash if r.within in {p.name for p in self.slots}]
        start = min(r.offset for r in inside)
        return start, max(r.end for r in inside) - start


def parse(path):
    try:
        raw = tomllib.loads(path.read_text())
        size = raw['build']['flash']['size']
        if not (size.endswith('MB') and size[:-2].isdigit()):
            raise ManifestError(f'flash size {size!r} must be a whole number of MB')
        return Device(
            name=raw['device']['name'],
            package=raw['build']['package'],
            flash_size=int(size[:-2]) << 20,
            partition_table=raw['partitions']['table'],
            partitions=tuple(Partition(**row) for row in raw['partitions']['rows']),
            flash=tuple(Owned(region, **value) for region, value in raw['owned'].items() if 'memory' not in value),
        )
    except (tomllib.TOMLDecodeError, KeyError, TypeError) as error:
        raise ManifestError(f'{path}: {error!r}') from None


def selected(name=None):
    name = name or os.environ.get('CYCLING_DEVICE') or None
    if name is None:
        found = sorted(DEVICES.glob('*/device.toml'))
        if len(found) != 1:
            names = ', '.join(p.parent.name for p in found)
            raise ManifestError(f'pass --device: there are {len(found)} device manifests ({names})')
        return parse(found[0])
    path = DEVICES / name / 'device.toml'
    if not path.is_file():
        raise ManifestError(f'no device manifest {path.relative_to(ROOT)}')
    return parse(path)
