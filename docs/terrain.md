# Terrain look-ahead

VANA predicts the climbs on the road ahead without a planned route. An offline
pack of Chile's rideable roads, each carrying its elevation, lives in the MMC
`TERRAIN` volume. On the bike, GPS fixes are matched to a road and the road is
followed ahead until it forks ambiguously. The elevation profile of that
stretch feeds the same climb detector the ride already uses. The climb page can
then announce a climb before it starts, and while climbing it shows what is
left.

This document covers the design. The code owns the exact constants:

- `packages/dev/terrain` builds packs;
- `packages/firmware/terrain` reads them, matches and predicts;
- `packages/firmware/vana` turns predictions into climbs and screens.

## Data sources and licences

| Data | Source | Licence | Why |
| --- | --- | --- | --- |
| Roads | OpenStreetMap, Geofabrik `chile-latest.osm.pbf` (350 MB) | ODbL 1.0 | The only open road network with Chile's mountain roads, tracks and cycleways, and their `ref`, `oneway`, `surface`, `bridge` and `tunnel` tags. |
| Elevation | Copernicus GLO-30 DEM, 1 arc-second (about 30 m), AWS open data bucket `copernicus-dem-30m` | Copernicus DEM licence: free use and redistribution of derived products with attribution | See below. |

**The pack is a derived database under the ODbL.** It carries this
attribution in its header sectors, and `cycling-terrain validate
--attribution` prints it:

> Road data (c) OpenStreetMap contributors, available under the Open Database
> License (ODbL) 1.0: https://www.openstreetmap.org/copyright. This pack is a
> derived database under the ODbL; packages/dev/terrain in
> https://github.com/patrikduksin/cycling rebuilds it from the OSM extract
> named below.
>
> Elevation produced using Copernicus WorldDEM-30 (c) DLR e.V. 2010-2014 and
> (c) Airbus Defence and Space GmbH 2014-2018 provided under COPERNICUS by the
> European Union and ESA; all rights reserved. The organisations in charge of
> the Copernicus programme by law or by delegation do not incur any liability
> for any use of the Copernicus WorldDEM-30.

The pack names the extract it came from, for example `osm 2026-10-16`. Anyone
can rebuild it with the public tools, which satisfies the ODbL offer of the
derived database. A device that shows map-derived data should credit
OpenStreetMap on an about or settings screen.

**Why GLO-30.** The alternatives each fail on one point:

- SRTM 1" (2000) has voids and C-band artefacts in the steep Andes, which is
  exactly where Chile's climbs are, and it is 25 years older.
- ALOS AW3D30 is good but has more voids at high relief and a weaker vertical
  accuracy statement.
- FABDEM removes trees and buildings, but its licence is non-commercial.
- Local 12.5 m ALOS PALSAR RTC data is not a consistent national DEM.

GLO-30 comes from TanDEM-X (2011-2015). It has the best published accuracy of
the free global DEMs (about 2 m absolute vertical, under 4 m in steep
terrain), no voids, and a licence that allows redistributing derived products.

GLO-30 is a surface model, so trees, buildings and bridge decks show up in it.
The builder compensates in three ways:

- It smooths along each road.
- It takes junction elevations from several samples.
- It draws tagged bridges and tunnels as straight lines between their ends.

## Size for Chile

These are the measured figures from the full build, with OSM data from
2026-10-16, the 15,625 µdeg grid and every rideable class:

| | |
| --- | --- |
| Tiles with roads | 115,048 of a 2,471 × 640 grid |
| Junction nodes / edges / shape vertices | 1.63 M / 1.62 M / 3.67 M |
| Pack | **83.8 MB** (12.7 MB of it the dense directory) |
| Tile size | median 278 B, p99 7.4 KB, max 45.3 KB (Santiago centre); 34 tiles over 32 KiB |
| Portals (nodes on tile boundaries) | 548,264; 46 unmatched (roads that really end on a boundary line) |
| Build time | 40 min on the laptop: 40 s reading OSM, the rest DEM sampling and smoothing |
| DEM download | 142 tiles, 4.1 GB, cached in `.local/terrain/dem` |

The pack fits the 1.25 GiB `TERRAIN` volume about fifteen times over, so
nothing needs cutting. Kept classes:

- trunk, primary, secondary and tertiary;
- unclassified, residential and living streets;
- untyped service roads (any `service=*`, such as parking aisles or
  driveways, is dropped);
- tracks;
- cycleways, paths and bridleways;
- footways, pedestrian ways and motorways that allow bicycles.

Ways that are private, `motorroad=yes` or closed to bicycles are dropped.

If neighbouring countries are ever added, Argentina and Bolivia would fit in
the same volume. The dense directory would then be the first thing to make
sparse.

## Building a pack

`packages/dev/terrain` is a hand-run uv project. It runs in `nix develop .#python`
as `uv run --project packages/dev/terrain --locked cycling-terrain <command>` and keeps downloads and national packs in the ignored `.local/terrain`:

1. **Download.** Get the Geofabrik extract and the GLO-30 tiles that cover
   the bounding box. Ocean tiles (403/404) are remembered as missing.
2. **Read ways.** `pyosmium` keeps rideable ways inside the grid's bounds and
   records for each:
   - its class;
   - its flags: oneway, link, unpaved, roundabout, bridge, tunnel;
   - its road group, a 16-bit hash of `ref`, else of `name`.

   `oneway=-1` reverses the way. Contraflow tags such as `oneway:bicycle=no`
   clear the oneway flag.
3. **Split at junctions.** A node shared by two ways, or appearing twice in
   one way, becomes a graph node.
4. **Elevation per edge.**
   - Densify to 20 m and sample the DEM bilinearly.
   - Smooth with a Gaussian (σ = 30 m) along the road, on a 5 m resampling.
   - Correct linearly so that both ends land exactly on their junction's
     elevation. A junction's elevation is the mean of five DEM samples within
     15 m, so every edge at a junction agrees.
   - Bridges and tunnels are straight lines between their ends.
5. **Simplify.** Run a 3D Douglas-Peucker: a point is kept if dropping it
   would move the road more than 3 m horizontally or 1 m vertically.
6. **Cut into tiles.** Each segment is cut exactly on grid lines, and each
   piece goes to the tile that holds its midpoint. Cut points become *portal*
   nodes that appear identically in both neighbouring tiles. This is how the
   device follows a road across a boundary without a global node id.
7. **Encode and validate.**
   - `validate` re-reads the whole pack.
   - It checks every CRC and every index range.
   - It checks that each adjacency entry belongs to its own node.
   - It checks that every portal has a twin at the same elevation.

The sample pack (`--sample`, Farellones and route G-21, 92 KB) and a G-21
track are committed under `packages/firmware/terrain/tests/data` for tests. So are
the 3 × 3 tiles around Plaza de Armas (`santiago-centro.terrain`, 180 KB,
the densest roads a map draws) and a synthetic course along its streets,
written by `cycling-terrain course` (see that folder's README).

## Pack format (version 3)

The pack is a single opaque image. The host writes it into the `TERRAIN`
volume through the volume pack tooling and the device reads it by byte
offset:

```sh
cargo dev files put terrain .local/terrain/chile.terrain --tag CHILE-TERRAIN-V1
cargo dev files put terrain .local/terrain/chile.terrain --verify
```

All integers are little-endian.

| Offset | Size | Content |
| --- | --- | --- |
| 0 | 512 | Header (below), CRC32 in its last 4 bytes |
| 512 | n × 512 | Attribution text, UTF-8 |
| `directory` | rows × cols × 8 | Per tile, row-major from the south-west: offset u32, length u32 (0 = no roads) |
| `data` | … | Tiles back to back |

Header fields, in order:

- magic `VANA-TERRAIN\0\0\0\0`;
- version u8 = 3, a zero byte, header sectors u16 (the header and its attribution);
- tile size µdeg u32, south i32 µdeg, west i32 µdeg;
- rows u16, cols u16;
- directory offset u32, data offset u32, total bytes u32, tile count u32;
- OSM timestamp u64;
- attribution offset u32, attribution length u32;
- source label (32 bytes).

The directory CRC32 sits at byte 120.

A tile is 1/64° square, about 1.7 × 1.4 km at Santiago. It has a 32-byte
header:

- `VT`, version, flags;
- row and col (so a misplaced read is caught);
- node, edge and vertex counts;
- longitude micro-metres per µdeg at the tile's latitude;
- CRC32 at byte 24, computed with that field zeroed.

Four arrays follow, all in tile-local µdeg (0..=tile size), with elevation as
a u16 of 0.2 m steps from −500 m (up to 12,607 m; the builder refuses anything outside):

| Record | Bytes | Fields |
| --- | --- | --- |
| Node | 8 | x, y, z, first adjacency index; sorted by (y, x) for binary search |
| Adjacency | 2 | edge << 1 \| (1 if the edge ends here) |
| Edge | 16 | from, to, first vertex u32, vertex count u16, class, flags, group u16, reserved |
| Vertex | 6 | x, y, z of interior shape points |

Version rules:

- The pack header version changes on any layout change; the device refuses
  any other version and treats the volume as having no pack.
- The volume pack tag is the host's label (`CHILE-TERRAIN-V1`). The volume
  pack's CRC covers the image. The device trusts the terrain header's own
  magic and version, not the tag.

## On the device

`packages/firmware/terrain` is `no_std` and allocation-free. It sees the pack only
through `trait Source { fn read(&mut self, offset, buf) }`.

### Tile cache

The cache lives in a caller-owned arena: 512 KiB of PSRAM on the C606. It is
cut into 8 KiB pages. A tile takes as many consecutive pages as it needs, up
to 48 KiB (the builder enforces the same limit). Nearly every tile fits in one
page, so the cache usually holds 64 tiles, about 150 km² of roads.

A new tile replaces the run of pages whose newest use is oldest. Loading is
incremental: one directory read, then 2 KiB chunks. The CRC and structure are
checked once, when the last chunk arrives. Tiles that are empty, corrupt or
too large go to a small "missing" ring, so they cost one read.

### Matching

Every new fix is matched against the edges within 40 m in the fix's tile and
its neighbours. A candidate's cost is:

- (distance / 15 m)²;
- plus (heading error / 35°)²;
- plus 4 when riding a oneway the wrong way;
- minus 1 for the current edge, or minus 0.5 for an edge joined to it.

The heading comes from the fix history: the bearing to the newest fix at
least 15 m back.

Hysteresis keeps the match steady:

- Another road must beat the current one by 1.0 on two consecutive fixes.
- The direction of travel on the current edge flips only for a heading error
  over 135°.
- Three fixes with nothing in range lose the match.

The match's confidence combines nearness, the margin over the runner-up and
steadiness.

The match also measures how far the rider has ridden along the matched edge
in the matched direction. The count starts at 0 when the match comes onto an
edge: the first match after power-on or a lost fix, a junction, or another
road taking over. It also starts at 0 when the direction flips, as at a
U-turn. The flip comes once the heading has turned, 20 to 25 m after the turn
at 18 km/h, so those metres are not counted. Riding back the other way
without a flip, as when wheeling the bike, lowers the count.

### Path prediction

From the matched point the predictor walks the graph and samples elevation
every 20 m, up to 10 km. It also samples the road just ridden, back along the
matched edge as far as the match has ridden it in this direction, up to
200 m. That walk stops at the edge's end, because the way the rider came from
a junction is a choice. Its last sample is where the road ridden ends, which
can be less than 20 m past the one before. After a U-turn, or when the first
match comes partway along an edge, the road behind the rider was not ridden
in this direction, so it is never sampled. At each junction ahead it
scores every way on:

- the turn angle (1 per 30°, capped at 4, so a hairpin is just a turn);
- staying on the same road group (−3);
- class changes (+0.8 per step down, −0.2 per step up);
- links (+1.5), tracks and paths (+2), cycleways (+1);
- wrong-way oneways and the road just ridden (never candidates).

On a roundabout it judges exits against the heading it entered with.

A clear winner (by at least 1.0) continues, with confidence scaled down by
the margin. A tie ends the prediction with **Fork**: VANA never guesses at
ambiguous junctions.

Other endings are:

- **Horizon** — the full 10 km was reached;
- **DeadEnd**;
- **MapEdge** — the pack has no tile there;
- **Uncertain** — confidence fell below 0.3;
- **Memory** — the road ahead needs more tiles than the cache can hold.

Portals carry the walk across tile boundaries.

### Scheduling

`Lookahead::step` is a state machine. Each call does one bounded unit of
work:

- read the header;
- load one chunk;
- match one fix;
- run one prediction.

A prediction that meets an absent tile returns its key. The engine loads it
over the next calls and restarts. Predictions run every 2 s, or sooner when
the match changes.

With none of that due, a step loads one chunk of a tile a map has asked for
(below).

VANA calls `step` once per main-loop pass, after the ride tick, so the
look-ahead never blocks a frame. On the sample ride a fix needs at most about
25 steps.

The device finds the ready pack in the `TERRAIN` volume, through
`volume::open` and `pack::open`. It looks at the volume again every 10 s. A
new, rewritten or removed pack resets the engine, as does a pack the engine
gave up on after read errors.

### Roads for the map

The map page draws the cached tiles' roads. `packages/firmware/terrain/src/roads.rs`
keeps the tile records private; callers see:

- `Header::tiles_under(corners)`: the tiles a convex view (four
  `(lat_e7, lon_e7)` corners, as a rectangle turned to the heading) touches;
- `Lookahead::want(keys)`: up to 16 tiles the map would like, replacing its
  last request. `step` loads them one chunk at a time, and only when no
  tile the matcher or predictor needs, no match and no prediction is due,
  so the map never delays the climb forecast. Map and look-ahead tiles share
  the one LRU arena;
- `Lookahead::roads(key)`: a cached tile's roads, `None` until it is cached.
  Each `Road` has a `RoadClass` (unknown class bytes read as `Path`; trunk,
  primary and secondary are `major`), its flags and its points, absolute
  `(lat_e7, lon_e7)` from the first node through the shape to the last.

Reading every road of the densest central-Santiago tile (848 edges, 1,858
points) took about 23 µs on the development laptop on 2026-11-16. To measure
it again, run `extraction_cost_per_tile` in
`packages/firmware/terrain/tests/santiago.rs` (see Tests below). That is a host
figure; the device cost is measured in the map's own extraction.

The map (`packages/firmware/vana/src/screens/ride/map/roads.rs`) asks only for the tiles
of its view, a quarter wider each way, that it does not yet hold at its
scale's detail, and copies one cached tile a look-ahead pass into a road
cache in its own PSRAM block. The tiles on the screen come first, so the
margin never crowds one out of the 16. The cache is heading-free: points
stay tile-local micro-degrees and each tile keeps its corner in the ride's
frame, so a fix only projects them. It holds the roads of one reading of
the pack (`Lookahead::pack`): a reset for a new, rewritten or removed pack
lets them all go. It holds 16 tiles, 4,096 roads and 8,192 points; a tile
that does not fit keeps its major roads, and STATUS `map_cuts` counts
it. Each copy:

- keeps the classes the map's scale draws: every road up to about 530 m
  ahead (about 48 km/h), and no service roads, tracks or paths further out.
  The detail changes only 30 m past that, at 560 m ahead going out and
  500 m coming in, so speed noise near 48 km/h does not swap it on every
  fix;
- joins a road to the last of its class when it starts where that one
  ended, so a street of many blocks is one polyline;
- simplifies it so no point strays more than half a pixel at the closest
  scale its detail is drawn at, which keeps hairpins.

The nine Santiago fixture tiles take 2,530 roads and 6,077 points at the
town detail; every street does not fit them whole. The ignored
`densest_views_of_central_santiago` prints how much road each scale's view
of the fixture draws over a grid of places and headings, and the densest
view of each scale; run it with
`cargo test -p vana --release --lib densest -- --ignored --nocapture`. Each fill rasterises the roads
once onto a 4-bit layer of the ground (two bits of coverage a class a
pixel), and a frame paints the ground and roads from it by table.

The map page's frame budget is 25 ms. A road extraction runs inside a
look-ahead pass, and a map fill draws the roads with the rest of the map. To
measure the frame time, the extraction and the fill on the device:

1. Build `cargo dev build --variant scripted-gnss` and flash it with
   `cargo dev flash-image`. After a two-minute hold its receiver rides
   the first 200 m of the fixture course backwards to Plaza de Armas, which
   shows TURN AROUND while the ride joins, turns there, rides the course,
   then 1.6 km off it, so the map also shows the way back to a junction far
   behind.
2. Put the fixture course's `course.dat` (the simulator writes it after an
   upload) on the card with `cargo dev files put course.dat <path>`, and
   restart.
3. Within the hold, `RIDE START` and page to the map.
4. Read STATUS (`display_frame_*`, `map_fill_max_us`,
   `map_extract_max_us`, `map_cuts`), end the ride, and pull the trace: its health
   windows hold the frame mean and max, and its `vana.present.map_fill`
   and `look_ahead.map_extract` stages the map's work.
5. Delete the course files and flash the rider's firmware back.

### Climbs ahead

`packages/firmware/vana-domain/src/ride/climb_ahead.rs` reruns the ride's own detector, with its
thresholds, over the predicted samples. A climb starts at 3% over 200 m and is
confirmed by 20 m of gain. It ends 10 m below its top, or when the grade over
200 m falls under 1%. For up to three climbs it records:

- the distance to the foot;
- length, gain and average grade;
- whether the climb runs past the horizon;
- its category.

The category uses the Garmin/Strava score, length (m) × grade (%), which is
the same as gain (m) × 100:

| Category | Cat 4 | Cat 3 | Cat 2 | Cat 1 | HC |
| --- | --- | --- | --- | --- | --- |
| Score from | 8,000 | 16,000 | 32,000 | 48,000 | 64,000 |

The forecast is usable only when the match is on a road and the prediction's
confidence is at least 50%. Otherwise the climb page draws from the barometer
alone. An unusable forecast decides nothing. It shows no climb, and the next
forecast does not inherit its climbs.

The detector runs from the rider, so it measures only the gain left ahead. On
the first metres of a climb that may be under the 20 m that confirms one.
Each forecast therefore also runs the detector over its own road just ridden
and then the road ahead. When a confirmed climb starts behind the rider and
tops out ahead, the rider is on it, and the rest of it is the climb under way.
A climb that a previous usable forecast found under way also stays under way,
for as long as the road ahead still rises at 1% over 200 m.

A climb under way or within 500 m is pinned to the ride's odometer
(`climb_ahead::Pinned`, about 1.2 KB in the look-ahead's PSRAM block). Its
foot stays where the map first put it, while each new forecast moves its top
and the road still ahead. The road ridden is kept, so the page can draw the
whole climb. The pin lets go 100 m past the top, or when a forecast shows no
climb before the foot or partway up. Within 200 m of the top the map no
longer sees the rest of the climb, so the pin stays. Pinning brings up the
climb page (ux-flows, Climb).

## Memory and CPU budget

| | |
| --- | --- |
| PSRAM | 512 KiB tile arena |
| Internal RAM | engine state about 3 KB (match, fix history, 501-sample profile); VANA forecast about 1.1 KB, copied into the view |
| MMC reads | at most one 2 KiB read per step; a ride across new country loads a tile every minute or two |
| CPU | one step per main-loop pass: a match is tens of edges, a prediction at most 2,000 edges and 501 samples |

The look-ahead must keep every frame within the 25 ms budget. Measure frame
time on the device as *Roads for the map* describes, and press-to-frame
latency with `cargo dev latency` ([testing harness](testing-harness.md)).

## Tests

- `packages/dev/terrain/tests` checks the builder's rules:
  - classification;
  - exact cuts and matching portals;
  - smoothing and simplification;
  - corrupt tiles;
  - the committed sample.
- `packages/firmware/terrain/src/tests.rs` builds synthetic one-tile packs for:
  - a crossing;
  - a fork;
  - a named road winning;
  - oneways;
  - roundabouts;
  - parallel-road hysteresis;
  - no pack or off the map;
  - a corrupt tile.

  Cache paging has its own unit test. The road API has tests for a road's
  points, the class bytes, a map's tiles waiting for the forecast, and the
  tiles under a turned view.
- `packages/firmware/terrain/tests/santiago.rs` reads every road of the central
  Santiago pack and checks each stays inside its tile. Its ignored
  `extraction_cost_per_tile` prints the host cost per tile; run it with
  `cargo test -p terrain --release --test santiago -- --ignored --nocapture`.
- `packages/firmware/terrain/tests/sample.rs` rides G-21 up to Farellones at 5 m/s with
  wandering GPS noise. It checks:
  - more than 98% of fixes match G-21;
  - more than 85% are confident;
  - fewer than 0.5% of confident predictions leave the real profile by more
    than 15 m;
  - the predicted reach has a median of at least 9 km and a p10 of at least
    3 km.

  An ignored test runs the same ride through the national pack and reads
  every tile in it. Run it with `CYCLING_TERRAIN_PACK=…/chile.terrain cargo
  test -p terrain -- --ignored`.
