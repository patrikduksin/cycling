import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Queue from 'effect/Queue'
import * as Stream from 'effect/Stream'
import * as Socket from 'effect/socket/Socket'
import { TestClock } from 'effect/testing'
import { TestHost } from 'effect/ui/testing'

import { encodeRelayMsg } from '../../protocol/frames.ts'
import { CloseCode, KEEPALIVE, SUBPROTOCOL } from '../../protocol/wire.ts'
import { browserRelay } from '../adapters/relay.ts'
import { parseRelayBase } from '../policy.ts'
import { mount, run } from './device.ts'
import { button, session, stored, text, welcomeFlags } from './fixtures.ts'

type Listener = (event: Socket.WebSocketEvent) => void
type EventName = 'open' | 'message' | 'error' | 'close'

/** A browser WebSocket as `effect/socket` sees it; `accept` echoes `cycling.v3` like the relay. */
class FakeWebSocket implements Socket.WebSocketLike {
  readyState = 0
  protocol = ''
  binaryType = 'blob'
  readonly sent: Array<string | Uint8Array> = []
  readonly closes: Array<number | undefined> = []
  private readonly listeners = new Map<EventName, Set<Listener>>()

  constructor(
    readonly url: string,
    readonly protocols: ReadonlyArray<string>,
  ) {}

  addEventListener(type: EventName, listener: Listener): void {
    const set = this.listeners.get(type) ?? new Set()
    set.add(listener)
    this.listeners.set(type, set)
  }

  removeEventListener(type: EventName, listener: Listener): void {
    this.listeners.get(type)?.delete(listener)
  }

  send(data: string | Uint8Array): void {
    this.sent.push(data)
  }

  close(code?: number): void {
    this.closes.push(code)
  }

  accept(): void {
    this.protocol = SUBPROTOCOL
    this.readyState = 1
    this.emit('open', {})
  }

  receive(data: string | ArrayBuffer): void {
    this.emit('message', { data })
  }

  drop(code: number): void {
    this.readyState = 3
    this.emit('close', { code })
  }

  private emit(type: EventName, event: Socket.WebSocketEvent): void {
    this.listeners.get(type)?.forEach(listener => listener(event))
  }
}

const welcome = encodeRelayMsg({
  _tag: 'Welcome',
  role: 'browser',
  snapshot: {
    device: null,
    port: null,
    expiresAt: 1,
    browserPresent: true,
    agentPresent: true,
  },
})

const dial = (raw: string) =>
  Effect.gen(function* () {
    const sockets: Array<FakeWebSocket> = []
    const webSocket = Layer.succeed(Socket.WebSocketConstructor)((
      url,
      options,
    ) => {
      const created = new FakeWebSocket(
        url,
        Array.isArray(options) ? options : [],
      )
      sockets.push(created)
      return created
    })
    const input = yield* Queue.unbounded<Uint8Array>()
    const written: Uint8Array[] = []
    const relay = Option.map(parseRelayBase(raw), base =>
      browserRelay({ base, webSocket }),
    )
    const { play } = yield* mount({
      relay,
      flags: { ...welcomeFlags(), stored: Option.some(stored) },
      link: {
        input: Stream.fromQueue(input),
        write: bytes =>
          Effect.sync(() => {
            written.push(bytes)
          }),
      },
    })
    const socket = sockets[0]
    if (!socket) return yield* Effect.die('expected a relay connection')
    socket.accept()
    socket.receive(welcome)
    yield* play.expect(text('connected')).toHaveCount(2)
    return { socket, play, input, written }
  })

test.each([
  ['wss://relay.test', 'wss://relay.test'],
  ['https://relay.test/', 'wss://relay.test'],
  ['http://localhost:1337', 'ws://localhost:1337'],
  ['  ws://127.0.0.1:8787  ', 'ws://127.0.0.1:8787'],
])(
  'resuming a session on %s keeps the owner key out of the URL and sends Bye before closing',
  (raw, expected) =>
    run(
      Effect.gen(function* () {
        const { socket, play } = yield* dial(raw)
        expect(socket.url).toBe(`${expected}/v3/browser/7KQM4XP2`)
        expect(socket.protocols).toEqual([
          'cycling.v3',
          `own.${session.ownerKey}`,
        ])
        expect(socket.binaryType).toBe('arraybuffer')
        yield* play.click(button('Disconnect'))
        yield* play.expect(text('Session ended')).toExist()
        expect(socket.sent.at(-1)).toBe('{"_tag":"Bye"}')
        expect(socket.closes).toContain(1000)
      }),
    ),
)

test('the relay carries both directions, keeps the session alive and stops sending after expiry', () =>
  run(
    Effect.gen(function* () {
      const { socket, play, input, written } = yield* dial('https://relay.test')
      socket.receive(Uint8Array.of(0, 1, 2, 3).buffer)
      socket.receive('pong')
      socket.receive('{"_tag":"Welcome","extra":1}')
      yield* Queue.offer(input, Uint8Array.of(7, 8))
      yield* TestHost.settle
      yield* TestClock.adjust(KEEPALIVE.intervalMs * 2)
      yield* play.expect(text('01 02 03')).toExist()
      expect(written).toEqual([Uint8Array.of(1, 2, 3)])
      expect(socket.sent).toContainEqual(Uint8Array.of(0, 7, 8))
      expect(
        socket.sent.filter(value => value === KEEPALIVE.ping),
      ).toHaveLength(2)
      socket.drop(CloseCode.expired)
      yield* play.expect(text('The session timed out.')).toExist()
      const count = socket.sent.length
      yield* Queue.offer(input, Uint8Array.of(9))
      yield* TestClock.adjust(KEEPALIVE.intervalMs)
      expect(socket.sent).toHaveLength(count)
    }),
  ))
