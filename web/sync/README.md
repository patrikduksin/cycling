# sync

The phone's cloud at https://sync.cycling.computer. The iPhone companion
uploads every finished ride (FIT) and every ride trace, and pulls the planned
workout to push it to the bike computer. Objects live in one R2 bucket under
`athletes/<athlete>/`; there is one athlete, `primary`, for now.

Every request carries `Authorization: Bearer <token>`, or gets 401. The
token is the Worker secret `SYNC_TOKEN` and lives in the main checkout's
ignored `.local/sync/token`.

| Request                       | Answer                                                           |
| ----------------------------- | ---------------------------------------------------------------- |
| `PUT /v1/rides/<name>.fit`    | 201 stored, 200 the same bytes were already there                |
| `HEAD /v1/rides/<name>.fit`   | 200 with `ETag` (the SHA-256), or 404                            |
| `DELETE /v1/rides/<name>.fit` | 204, also when there was none                                    |
| `GET /v1/rides`               | `{"rides":[{"name","size","uploaded"}]}`, `name` without `.fit`  |
| `PUT /v1/traces/<name>.trace` | as rides, `HEAD`, `DELETE` and `GET /v1/traces` too              |
| `PUT /v1/logs/<name>.jsonl`   | as rides, up to 1 MiB; `GET` reads it back, `GET /v1/logs` lists |
| `GET /v1/workout`             | 200 with the stored body, its `Content-Type` and `ETag`, or 204  |
| `PUT /v1/workout`             | 201 set, 200 unchanged; the reply carries the new `ETag`         |
| `DELETE /v1/workout`          | 204                                                              |

- `<name>` is 1 to 96 of `A-Z a-z 0-9 . _ -`; anything else is 400.
- A PUT with different bytes under an existing name replaces them (201).
- Bodies are capped: a ride at 16 MiB, a trace at 64 MiB, the workout at
  64 KiB (413 over). An empty body is 400. The Worker reads a body whole to
  hash it, because R2 fixes an object's metadata when it is written.
- The workout body is opaque: the Worker stores and returns exactly the
  bytes the device's `PUT /api/workouts` takes. The phone pushes it again
  when the `ETag` differs from the one it last pushed.
- Each stored ride whose bytes changed calls `onRideStored` in
  `src/handle.ts`, which only logs for now. Strava upload and our own
  processing hang off it.

Set tonight's workout, from the main checkout:

```console
curl -fsS -X PUT https://sync.cycling.computer/v1/workout \
  -H "Authorization: Bearer $(cat .local/sync/token)" \
  -H 'Content-Type: application/octet-stream' \
  --data-binary @tonight.workout
```

`bun test web/sync` runs the contract in process against a memory store;
`sh web/sync/test/offline-smoke.sh` runs the same tests against the Worker
under `alchemy dev`, R2 included, with no network. Deploy with the stack
([web/README.md](../README.md#deploy)) and `SYNC_TOKEN` set:

```console
AGENT_TOKEN=$(cat .local/bridge/token) SYNC_TOKEN=$(cat .local/sync/token) \
  bun alchemy deploy --stage prod --yes
```
