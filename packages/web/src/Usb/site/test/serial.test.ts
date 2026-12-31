import { afterEach, beforeEach, expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import { TestClock } from 'effect/testing'
import { TestHost } from 'effect/ui/testing'

import { makeWebSerial } from '../adapters/serial.ts'
import { REACQUIRE } from '../policy.ts'
import { mount, run } from './device.ts'
import { button, identity, otherIdentity, text } from './fixtures.ts'

interface Call {
  readonly name: string
  readonly detail?: unknown
}

/** A port as Chrome exposes it: ids, open/close, two streams and signals. */
class FakePort {
  readable: ReadableStream<Uint8Array> | null = null
  writable: WritableStream<Uint8Array> | null = null
  readonly calls: Array<Call> = []
  readonly written: Array<ReadonlyArray<number>> = []
  private incoming: ReadableStreamDefaultController<Uint8Array> | undefined

  constructor(
    private readonly info: { usbVendorId: number; usbProductId: number },
  ) {}

  getInfo() {
    return this.info
  }

  open(options: unknown): Promise<void> {
    this.calls.push({ name: 'open', detail: options })
    this.readable = new ReadableStream<Uint8Array>({
      start: controller => {
        this.incoming = controller
      },
    })
    this.writable = new WritableStream<Uint8Array>({
      write: chunk => {
        this.written.push(Array.from(chunk))
      },
    })
    return Promise.resolve()
  }

  close(): Promise<void> {
    this.calls.push({ name: 'close' })
    this.readable = null
    this.writable = null
    return Promise.resolve()
  }

  setSignals(signals: unknown): Promise<void> {
    this.calls.push({ name: 'setSignals', detail: signals })
    return Promise.resolve()
  }

  receive(...bytes: Array<number>): void {
    this.incoming?.enqueue(Uint8Array.from(bytes))
  }

  unplug(): void {
    this.incoming?.error(new DOMException('lost', 'NetworkError'))
  }
}

const makePort = (info: { usbVendorId: number; usbProductId: number }) =>
  new FakePort(info)

const listeners = new Set<() => void>()
let granted: Array<FakePort> = []
let chosen: FakePort | undefined
const originalSerial = Object.getOwnPropertyDescriptor(navigator, 'serial')

beforeEach(() => {
  granted = []
  chosen = undefined
  listeners.clear()
  Object.defineProperty(navigator, 'serial', {
    configurable: true,
    value: {
      getPorts: () => Promise.resolve(granted),
      requestPort: () =>
        chosen === undefined
          ? Promise.reject(new DOMException('none', 'NotFoundError'))
          : Promise.resolve(chosen),
      addEventListener: (_type: string, listener: () => void) => {
        listeners.add(listener)
      },
      removeEventListener: (_type: string, listener: () => void) => {
        listeners.delete(listener)
      },
    },
  })
})

afterEach(() => {
  if (originalSerial === undefined) {
    Reflect.deleteProperty(navigator, 'serial')
  } else {
    Object.defineProperty(navigator, 'serial', originalSerial)
  }
})

const c606 = {
  usbVendorId: identity.vendorId,
  usbProductId: identity.productId,
}
test('the selected board streams both ways and stays selected after it reappears next to an identical device', () =>
  run(
    Effect.gen(function* () {
      const picked = makePort(c606)
      const twin = makePort(c606)
      const other = makePort({
        usbVendorId: otherIdentity.vendorId,
        usbProductId: otherIdentity.productId,
      })
      granted = [other, twin, picked]
      const { play, send, outgoing } = yield* mount({ serial: makeWebSerial() })
      yield* play.click(button('Connect device'))
      yield* play.expect(button('Connect device')).toBeEnabled()
      chosen = picked
      yield* play.click(button('Connect device'))
      yield* play.expect(text('open at 115200')).toExist()
      expect(picked.calls[0]).toEqual({
        name: 'open',
        detail: { baudRate: 115_200, bufferSize: 65_536 },
      })
      yield* send({ _tag: 'Console', bytes: Uint8Array.of(0, 255, 17, 19) })
      expect(picked.written).toEqual([[0, 255, 17, 19]])
      picked.receive(1, 2)
      yield* Effect.yieldNow
      yield* TestHost.settle
      yield* TestClock.adjust(100)
      yield* play.expect(text('01 02')).toExist()
      expect(outgoing).toContainEqual({
        _tag: 'Console',
        bytes: Uint8Array.of(1, 2),
      })
      granted = [other]
      picked.unplug()
      yield* Effect.yieldNow
      yield* play.expect(text('reconnecting')).toExist()
      expect(listeners.size).toBe(1)
      granted = [twin, picked]
      listeners.forEach(listener => listener())
      yield* Effect.yieldNow
      yield* play.expect(text('open at 115200')).toExist()
      yield* play.click(button('Disconnect'))
      yield* play.expect(text('Session ended')).toExist()
      expect(picked.calls.map(call => call.name)).toEqual([
        'open',
        'close',
        'open',
        'close',
      ])
      expect(twin.calls).toEqual([])
      expect(other.calls).toEqual([])
    }),
  ))

test('when the original board is gone a reset finds the unused matching port and skips a busy one', () =>
  run(
    Effect.gen(function* () {
      const picked = makePort(c606)
      chosen = picked
      granted = [picked]
      const { play } = yield* mount({ serial: makeWebSerial() })
      yield* play.click(button('Connect device'))
      yield* play.expect(text('open at 115200')).toExist()
      const busy = makePort(c606)
      const free = makePort(c606)
      yield* Effect.promise(() => busy.open({}))
      granted = [busy, free]
      picked.unplug()
      yield* Effect.yieldNow
      yield* play.expect(text('open at 115200')).toExist()
      expect(busy.calls).toHaveLength(1)
      expect(free.calls.map(call => call.name)).toEqual(['open'])
    }),
  ))

test('a vanished selection can be chosen again and times out cleanly if unplugged later', () =>
  run(
    Effect.gen(function* () {
      const picked = makePort(c606)
      chosen = picked
      const { play } = yield* mount({ serial: makeWebSerial() })
      yield* play.click(button('Connect device'))
      yield* play.expect(text('in use by another program or tab')).toExist()
      granted = [picked]
      yield* play.click(button('Choose device again'))
      yield* play.expect(text('open at 115200')).toExist()
      granted = []
      picked.unplug()
      yield* Effect.yieldNow
      yield* play.expect(text('reconnecting')).toExist()
      yield* TestClock.adjust(REACQUIRE.timeoutMs)
      yield* play.expect(text('did not come back')).toExist()
      expect(listeners.size).toBe(0)
    }),
  ))
