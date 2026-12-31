# Terrain packs

Host pipeline for the offline road and elevation pack behind VANA's climb
look-ahead. The design, data sources, licences and pack format are in
[docs/terrain.md](../../../docs/terrain.md). It is a hand-run uv project: run it
from the repository root in `nix develop .#python`.

```sh
uv run --project packages/dev/terrain --locked cycling-terrain download            # Geofabrik Chile + Copernicus GLO-30 into .local/terrain
uv run --project packages/dev/terrain --locked cycling-terrain build               # .local/terrain/chile.terrain (about 40 min, 84 MB)
uv run --project packages/dev/terrain --locked cycling-terrain validate .local/terrain/chile.terrain --allow-dead-ends
uv run --project packages/dev/terrain --locked cycling-terrain build --sample --out packages/firmware/terrain/tests/data/farellones.terrain
uv run --project packages/dev/terrain --locked cycling-terrain trace packages/firmware/terrain/tests/data/farellones.terrain G-21 --out track.csv
uv run --project packages/dev/terrain --locked cycling-terrain course packages/firmware/terrain/tests/data/santiago-centro.terrain --start=-33.4378,-70.6505 --out course.gpx
```

Downloads and national packs stay in the ignored `.local/terrain`. The small
Farellones and central-Santiago packs are committed for tests, with their
attribution in
[packages/firmware/terrain/tests/data](../../firmware/terrain/tests/data/README.md).
