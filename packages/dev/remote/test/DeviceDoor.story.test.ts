import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

import { startAgent } from './support/agent.ts'
import { fakeRelay, OPEN_SNAPSHOT } from './support/fakeRelay.ts'
import { doorClient, fakePage, FAKE_MAC, md5 } from './support/visitor.ts'

test(
  'back up through a relay outage, recover a missing write acknowledgement without writing twice, verify and reboot',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
          const page = yield* fakePage(relay, {
            drops: 'Read',
            losesAnswerOf: 'Write',
          })
          const { dir, flasher, until, exit } = yield* startAgent(relay)
          yield* until('CYCLING_FLASHER=')
          const door = yield* doorClient(flasher)
          expect(yield* door.ask({ op: 'enter' })).toEqual({
            ok: {
              mac: FAKE_MAC,
              family: 'ESP32',
              model: 'ESP32-D0WD-V3',
              revision: '3',
              features: ['Wi-Fi', 'BT', 'Dual Core'],
              crystal_mhz: 40,
              flash: { manufacturer: 0xc8, device: 0x4016, size: 0x400000 },
              usb: { vendor_id: 0x1a86, product_id: 0x7523 },
              security: null,
            },
          })

          const readPath = join(dir, 'read.bin')
          const read = yield* door.ask({
            op: 'read',
            address: 0x8000,
            size: 0x48000,
            path: readPath,
          })
          const readBack = new Uint8Array(
            yield* Effect.promise(() => readFile(readPath)),
          )
          expect(readBack).toEqual(page.flash.slice(0x8000, 0x50000))
          expect(read).toEqual({ ok: { md5: md5(readBack) } })

          const image = new Uint8Array(0x21000).map(
            (_, i) => (i * 7 + 3) & 0xff,
          )
          const imagePath = join(dir, 'image.bin')
          yield* Effect.promise(() => writeFile(imagePath, image))
          expect(
            yield* door.ask({ op: 'write', address: 0x60000, path: imagePath }),
          ).toEqual({ ok: { md5: md5(image) } })
          expect(page.flash.slice(0x60000, 0x81000)).toEqual(image)
          expect(
            yield* door.ask({
              op: 'verify',
              address: 0x60000,
              path: imagePath,
            }),
          ).toEqual({ ok: { matched: true } })
          expect(
            yield* door.ask({
              op: 'verify',
              address: 0x61000,
              path: imagePath,
            }),
          ).toEqual({ ok: { matched: false } })
          expect(
            yield* door.ask({ op: 'digest', address: 0x60000, size: 0x21000 }),
          ).toEqual({ ok: { md5: md5(image) } })

          const bootPath = join(dir, 'boot.log')
          expect(
            yield* door.ask({ op: 'reboot', seconds: 0.5, path: bootPath }),
          ).toEqual({ ok: { captured: true } })
          expect(
            yield* Effect.promise(() => readFile(bootPath, 'utf8')),
          ).toContain('ESP-ROM:esp32s3')

          door.socket.end()
          yield* page.released
          expect(yield* relay.connections).toBe(3)
          const ops = yield* page.ops
          expect(ops.map(op => op._tag)).toEqual([
            'Enter',
            'Read',
            'Read',
            'Write',
            'Write',
            'Digest',
            'Digest',
            'Digest',
            'Reboot',
            'Release',
          ])
          expect(new Set(ops.map(op => op.lease)).size).toBe(1)
          expect(page.writes()).toBe(1)
          yield* relay.closeAgent(4000)
          const { code, stderr } = yield* exit
          expect(code).toBe(0)
          expect(stderr).toContain('flasher: read 288 KiB at 0x8000')
          expect(stderr).toContain('flasher: write at 0x60000')
          expect(stderr).toContain('flasher: reboot')
          expect(stderr).not.toContain(FAKE_MAC)
        }),
      ),
    ),
  20_000,
)

test(
  'reject unsafe requests and a concurrent flasher, then release the lease for a new client that retries a transfer gap',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
          const page = yield* fakePage(relay, {
            refuses: { op: 'Write', reason: 'transferGap' },
          })
          const { dir, flasher, until, exit } = yield* startAgent(relay)
          yield* until('CYCLING_FLASHER=')
          const first = yield* doorClient(flasher)
          for (const request of [
            { op: 'erase' },
            { op: 'read', address: 0, size: 16, path: 'relative' },
            {
              op: 'read',
              address: 0xff0000,
              size: 0x20000,
              path: join(dir, 'overflow.bin'),
            },
          ]) {
            expect(yield* first.ask(request)).toMatchObject({
              error: { reason: 'badRequest' },
            })
          }
          expect(yield* page.ops).toEqual([])
          expect(yield* first.ask({ op: 'enter' })).toHaveProperty('ok')
          const competing = yield* doorClient(flasher)
          expect(yield* competing.ask({ op: 'enter' })).toMatchObject({
            error: { reason: 'busy' },
          })
          first.socket.terminate()
          yield* page.released

          const next = yield* doorClient(flasher)
          expect(yield* next.ask({ op: 'enter' })).toHaveProperty('ok')
          const ops = yield* page.ops
          expect(ops.map(op => op._tag)).toEqual(['Enter', 'Release', 'Enter'])
          expect(ops[0]?.lease).toBe(ops[1]?.lease)
          expect(ops[2]?.lease).not.toBe(ops[0]?.lease)
          const image = new Uint8Array(0x4000).fill(0x5a)
          const path = join(dir, 'image.bin')
          yield* Effect.promise(() => writeFile(path, image))
          expect(
            yield* next.ask({ op: 'write', address: 0x30000, path }),
          ).toEqual({ ok: { md5: md5(image) } })
          expect(page.flash.slice(0x30000, 0x34000)).toEqual(image)
          expect(
            (yield* page.ops).filter(op => op._tag === 'Write'),
          ).toHaveLength(2)
          expect(page.writes()).toBe(1)
          next.socket.end()
          yield* relay.closeAgent(4000)
          expect((yield* exit).code).toBe(0)
        }),
      ),
    ),
  15_000,
)
