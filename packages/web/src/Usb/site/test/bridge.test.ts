import { expect, test } from 'bun:test'
import * as Deferred from 'effect/Deferred'
import * as Effect from 'effect/Effect'
import * as Queue from 'effect/Queue'
import * as Ref from 'effect/Ref'
import * as Stream from 'effect/Stream'
import { TestClock } from 'effect/testing'
import { TestHost } from 'effect/ui/testing'

import { MONITOR_WINDOW_MS } from '../dataplane.ts'
import { DEMO_CHIP } from '../dev/memorySession.ts'
import { WRITE_QUEUE_FRAMES } from '../policy.ts'
import { lease, mount, run } from './device.ts'
import { button, text } from './fixtures.ts'

test('the flasher waits for a slow console close and hands the device back to the visitor', () =>
  run(
    Effect.gen(function* () {
      const close = yield* Deferred.make<void>()
      const { play, calls, request, outgoing, memory } = yield* mount({
        closing: Deferred.await(close),
      })
      yield* Effect.addFinalizer(() => Deferred.succeed(close, undefined))
      yield* play.click(button('Connect device'))
      yield* play.expect(text('open at 115200')).toExist()
      yield* request(1, { _tag: 'Enter', lease })
      yield* play.expect(text('Your device is entering update mode.')).toExist()
      expect(calls).toEqual(['open console', 'closing console'])
      yield* Deferred.succeed(close, undefined)
      yield* play.expect(text('Your device is in update mode.')).toExist()
      expect(calls).toEqual([
        'open console',
        'closing console',
        'closed console',
        'grant flasher',
      ])
      expect(outgoing.at(-1)).toMatchObject({
        _tag: 'OpResult',
        id: 1,
        outcome: { _tag: 'Entered', chip: { mac: DEMO_CHIP.mac } },
      })
      expect(JSON.stringify(play.root.model())).not.toContain(DEMO_CHIP.mac)
      yield* play.click(button('Restart device'))
      yield* play.expect(text('open at 115200')).toExist()
      expect(calls.slice(-2)).toEqual(['closed flasher', 'open console'])
      expect(yield* Ref.get(memory.writes)).toBe(0)
    }),
  ))

test('the console forwards bytes in both directions and reports drops while the relay reconnects', () =>
  run(
    Effect.gen(function* () {
      const input = yield* Queue.unbounded<Uint8Array>()
      const written: Uint8Array[] = []
      const { play, send, outgoing } = yield* mount({
        link: {
          input: Stream.fromQueue(input),
          write: bytes =>
            Effect.sync(() => {
              written.push(bytes)
            }),
        },
      })
      yield* play.click(button('Connect device'))
      const bytes = Uint8Array.of(1, 2, 3)
      yield* Queue.offer(input, bytes)
      yield* TestHost.settle
      yield* TestClock.adjust(10)
      yield* Queue.offer(input, Uint8Array.of(4))
      yield* send({ _tag: 'Console', bytes })
      yield* TestClock.adjust(MONITOR_WINDOW_MS)
      yield* play.expect(text('01 02 03 04')).toExist()
      expect(written).toEqual([bytes])
      expect(
        outgoing
          .filter(frame => frame._tag === 'Console')
          .map(frame => frame.bytes),
      ).toEqual([bytes, Uint8Array.of(4)])
      yield* send({ _tag: 'Closed', code: 1006 })
      yield* Queue.offer(input, bytes)
      yield* TestHost.settle
      yield* TestClock.adjust(MONITOR_WINDOW_MS)
      yield* play.expect(text('Dropped')).toExist()
      yield* play.expect(text('reconnecting')).toExist()
      expect(outgoing.filter(frame => frame._tag === 'Console')).toHaveLength(2)
    }),
  ))

test('an unresponsive port bounds queued bytes while control and session close still get through', () =>
  run(
    Effect.gen(function* () {
      const { play, send, request, outgoing } = yield* mount({
        link: { input: Stream.never, write: () => Effect.never },
      })
      yield* play.click(button('Connect device'))
      for (let n = 0; n < WRITE_QUEUE_FRAMES + 5; n++)
        yield* send({ _tag: 'Console', bytes: Uint8Array.of(n) })
      yield* TestClock.adjust(MONITOR_WINDOW_MS)
      yield* play.expect(text('Dropped')).toExist()
      yield* play.expect(text('4 B')).toExist()
      yield* request(1, { _tag: 'Release', lease })
      expect(outgoing.at(-1)).toMatchObject({
        _tag: 'OpResult',
        id: 1,
        outcome: { _tag: 'Released' },
      })
      yield* send({ _tag: 'Closed', code: 4410 })
      yield* play.expect(text('Another tab took over this session.')).toExist()
    }),
  ))
