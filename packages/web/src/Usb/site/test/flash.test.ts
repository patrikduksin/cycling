import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Ref from 'effect/Ref'
import { TestClock } from 'effect/testing'
import { HtmlLocator } from 'effect/ui/html/testing'
import { TestHost } from 'effect/ui/testing'

import { md5Hex } from '../../flasher/Flasher.ts'
import { FAMILIES } from '../../flasher/families.ts'
import { opDataFrames } from '../../protocol/frames.ts'
import { ChipFamily, Md5, OP_PROGRESS_MS } from '../../protocol/ops.ts'
import {
  demoFlash,
  DEMO_PARTITIONS,
  encodeOtadata,
  encodePartitionTable,
} from '../dev/image.ts'
import { lease, mount, run } from './device.ts'
import { button, requestId, text } from './fixtures.ts'

const enter = (options?: Parameters<typeof mount>[0]) =>
  Effect.gen(function* () {
    const device = yield* mount(options)
    yield* device.play.click(button('Connect device'))
    yield* device.request(1, { _tag: 'Enter', lease })
    if (options?.bytesPerSecond) yield* TestClock.adjust('1 second')
    yield* device.play.expect(text('Your device is in update mode.')).toExist()
    return device
  })

const region = { address: 0x760000, size: 70 * 1024 }
const payload = Uint8Array.from({ length: region.size }, (_, i) => i % 251)
const md5 = Md5.make(md5Hex(payload))
const write = { _tag: 'Write', region, lease, md5 } as const

test('a complete transfer waits for consent, writes once and reads the bytes back in order', () =>
  run(
    Effect.gen(function* () {
      const { request, send, play, memory, outgoing, flash } = yield* enter()
      yield* request(2, write)
      for (const frame of opDataFrames(requestId(2), payload))
        yield* send(frame)
      expect(yield* Ref.get(memory.writes)).toBe(0)
      yield* play.expect(text(/ota_1 .*0x760000/)).toExist()
      yield* play.click(button('Allow'))
      expect(yield* Ref.get(memory.writes)).toBe(1)
      expect(flash.slice(region.address, region.address + region.size)).toEqual(
        payload,
      )
      expect(outgoing.at(-1)).toMatchObject({
        _tag: 'OpResult',
        id: 2,
        outcome: { _tag: 'Written', md5 },
      })
      yield* request(2, write)
      expect(yield* Ref.get(memory.writes)).toBe(1)
      yield* request(3, { _tag: 'Read', lease, region })
      const frames = outgoing.filter(frame => frame._tag === 'OpData')
      let offset = 0
      for (const frame of frames) {
        expect(frame.id).toBe(requestId(3))
        expect(frame.offset).toBe(offset)
        expect(frame.bytes).toEqual(
          payload.slice(offset, offset + frame.bytes.length),
        )
        offset += frame.bytes.length
      }
      expect(offset).toBe(region.size)
      expect(outgoing.at(-1)).toMatchObject({
        _tag: 'OpResult',
        id: 3,
        outcome: { _tag: 'Read', md5 },
      })
      expect(JSON.stringify(play.root.model())).not.toContain('OpData')
    }),
  ))

test.each(['missing frame', 'corrupt', 'stalled'] as const)(
  'a %s upload never reaches flash and the developer can continue checking the device',
  mode =>
    run(
      Effect.gen(function* () {
        const { request, send, play, memory, outgoing, flash } = yield* enter()
        yield* request(2, write)
        yield* play.click(button('Allow'))
        const bytes = mode === 'corrupt' ? new Uint8Array(region.size) : payload
        for (const [index, frame] of [
          ...opDataFrames(requestId(2), bytes),
        ].entries()) {
          if (mode === 'missing frame' && index === 1) continue
          yield* send(frame)
          if (mode === 'stalled') break
        }
        if (mode === 'stalled') yield* TestClock.adjust('21 seconds')
        yield* play.expect(text('failed')).toExist()
        expect(outgoing.at(-1)).toMatchObject({
          _tag: 'OpResult',
          id: 2,
          outcome: {
            _tag: 'Failed',
            reason: mode === 'corrupt' ? 'payloadMismatch' : 'transferGap',
          },
        })
        expect(yield* Ref.get(memory.writes)).toBe(0)
        expect(flash[region.address]).toBe(0xff)
        yield* request(3, { _tag: 'Digest', region, lease })
        expect(outgoing.at(-1)).toMatchObject({
          _tag: 'OpResult',
          id: 3,
          outcome: { _tag: 'Digest' },
        })
      }),
    ),
)

test.each(['Read', 'Digest'] as const)(
  'a long %s reports progress each second until the result',
  kind =>
    run(
      Effect.gen(function* () {
        const { request, play, outgoing } = yield* enter({
          digestMs: 5000,
          bytesPerSecond: 16 * 1024,
        })
        yield* play.expect(button('Restart device')).toBeEnabled()
        yield* request(2, {
          _tag: kind,
          region: { address: 0x10000, size: 80 * 1024 },
          lease,
        })
        const beats = () =>
          outgoing.filter(
            message => message._tag === 'OpProgress' && message.id === 2,
          )
        for (let second = 1; second <= 5; second++) {
          expect(beats()).toHaveLength(second)
          yield* TestClock.adjust(OP_PROGRESS_MS)
          yield* TestHost.settle
        }
        expect(outgoing.at(-1)).toMatchObject({
          _tag: 'OpResult',
          id: 2,
          outcome: { _tag: kind },
        })
        const count = beats().length
        yield* TestClock.adjust(OP_PROGRESS_MS * 3)
        expect(beats()).toHaveLength(count)
      }),
    ),
)

test.each(ChipFamily.literals)(
  'the developer can identify a %s without putting the chip ID on the visitor page',
  family =>
    run(
      Effect.gen(function* () {
        expect(Object.keys(FAMILIES)).toHaveLength(ChipFamily.literals.length)
        expect(FAMILIES[family]).toBeDefined()
        const { outgoing, play } = yield* enter({ family })
        expect(outgoing.at(-1)).toMatchObject({
          _tag: 'OpResult',
          id: 1,
          outcome: { _tag: 'Entered', chip: { family } },
        })
        expect(JSON.stringify(play.root.model())).not.toContain('020000000001')
      }),
    ),
)

test.each([
  ['newest valid slot', [1, 2], 0x760000, /writing ota_1, the firmware/],
  [
    'sequence wrap across slots',
    [3, 2],
    0x10000,
    /writing ota_0, the firmware/,
  ],
  ['bad checksum', [1, 2], 0x10000, /writing ota_0, the firmware/],
  ['factory fallback', [], 0xf00000, /writing factory, the firmware/],
  ['erased records', [], 0x10000, /writing ota_0, the firmware/],
  ['no partition table', [], 0x760000, /leaves it incomplete/],
] as const)(
  'the interruption warning follows the device table with %s',
  (mode, seqs, address, warning) =>
    run(
      Effect.gen(function* () {
        const flash = demoFlash()
        const records = encodeOtadata(seqs)
        if (mode === 'bad checksum') {
          // A reference first record and a broken second record from a partial update.
          records.set([0x9a, 0x98, 0x43, 0x47], 28)
          records[0x1000 + 28] = 0
        }
        flash.set(records, 0xd000)
        if (mode === 'factory fallback')
          flash.set(
            encodePartitionTable([
              ...DEMO_PARTITIONS,
              { label: 'factory', type: 0, subtype: 0, address, size: 0x1000 },
            ]),
            0x8000,
          )
        if (mode === 'no partition table') flash.fill(0xff, 0x8000, 0x9000)
        const { play, request } = yield* enter({ flash })
        yield* request(2, { ...write, region: { address, size: 0x1000 } })
        yield* play.click(button('Allow'))
        yield* play.click(button('Disconnect'))
        yield* play
          .expect(HtmlLocator.role('alertdialog', { name: 'Stop writing' }))
          .toHaveText(warning)
        yield* play.click(button('Keep going'))
      }),
    ),
)

test.each([0, 0x1000, 0x2000])(
  'bootloader offsets at %d name only the actual bootloader but warn for all reserved boot sectors',
  offset =>
    run(
      Effect.gen(function* () {
        const { play, request } = yield* enter({ bootloaderOffset: offset })
        yield* request(2, { ...write, region: { address: offset, size: 0x10 } })
        yield* play.expect(text(/the bootloader \(/)).toExist()
        yield* play.click(button('Not now'))
        yield* request(3, { ...write, region: { address: 0, size: 0x10 } })
        if (offset > 0)
          yield* play.expect(text(/16 B at 0x0/)).toHaveText('16 B at 0x0.')
        yield* play.click(button('Allow'))
        yield* play.click(button('Disconnect'))
        yield* play.expect(text(/writing the bootloader/)).toExist()
      }),
    ),
)
