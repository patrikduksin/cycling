import { expect } from 'bun:test'
import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Exit from 'effect/Exit'
import * as Layer from 'effect/Layer'
import * as Queue from 'effect/Queue'
import * as Random from 'effect/Random'
import * as Schema from 'effect/Schema'
import * as Scope from 'effect/Scope'
import * as Stream from 'effect/Stream'
import * as HttpClient from 'effect/http/HttpClient'
import * as Socket from 'effect/socket/Socket'

import { type Binary } from '../src/Usb/protocol/frames.ts'
import {
  type Code,
  mintCode,
  mintOwnerKey,
  type OwnerKey,
  RequestId,
  type Role,
} from '../src/Usb/protocol/ids.ts'
import {
  type BrowserMsg,
  type ToAgent,
  type ToBrowser,
} from '../src/Usb/protocol/messages.ts'
import { Lease, type OpOutcome } from '../src/Usb/protocol/ops.ts'
import {
  type Receives,
  type RelayEvent,
  relaySocket,
  type Sends,
} from '../src/Usb/protocol/socket.ts'
import {
  agentProtocols,
  browserProtocols,
  CloseCode,
  KEEPALIVE,
  MAX_FRAME_BYTES,
  sessionPath,
  SUBPROTOCOL,
} from '../src/Usb/protocol/wire.ts'

declare const WebSocket: new (
  url: string | URL,
  options: Bun.WebSocketOptions,
) => WebSocket

export class RelayUrl extends Context.Service<RelayUrl, string>()(
  'cycling/test/relay',
) {}
export const agentToken = 'local-integration-agent-test-token'
const ORIGIN = 'http://localhost:5173'
const WAIT = '3 seconds'

class SmokeFailure extends Schema.TaggedError<
  SmokeFailure,
  { readonly brand: unique symbol }
>()('SmokeFailure', { message: Schema.String }) {}

const fail = (message: string) => Effect.fail(new SmokeFailure({ message }))
interface Dial<R extends Role> {
  readonly role: R
  readonly path: string
  readonly protocols: ReadonlyArray<string>
  readonly ip: string
  readonly origin?: string | undefined
}

/**
 * The global WebSocket constructor, plus the handshake headers a browser
 * would send for free: the relay keys its rate limit on `cf-connecting-ip`
 * and checks `Origin`. `Socket.layerWebSocketConstructorGlobal` rejects
 * headers, so each dial gets its own constructor.
 */
const dialer = (dial: Dial<Role>) =>
  Layer.succeed(Socket.WebSocketConstructor)((url, options) => {
    const headers: Record<string, string> = { 'cf-connecting-ip': dial.ip }
    if (dial.origin !== undefined) {
      headers['origin'] = dial.origin
    }
    const client =
      options === undefined ||
      typeof options === 'string' ||
      Array.isArray(options)
        ? { protocols: options }
        : options
    return new WebSocket(url, { ...client, headers })
  })

const dialFailure = (label: string, detail: string) =>
  new SmokeFailure({ message: `${label}: ${detail}` })

type Heard<R extends Role> = RelayEvent<Receives<R>>

interface Listener {
  readonly label: string
  readonly next: Effect.Effect<RelayEvent<ToBrowser | ToAgent>, SmokeFailure>
}

interface Peer<R extends Role> extends Listener {
  readonly send: (item: Binary | Sends<R>) => Effect.Effect<boolean>
  readonly next: Effect.Effect<Heard<R>, SmokeFailure>
  readonly leave: Effect.Effect<void>
}

const within = <A>(label: string, inbox: Queue.Queue<A>) =>
  Queue.take(inbox).pipe(
    Effect.timeoutOrElse({
      duration: WAIT,
      orElse: () => fail(`${label}: nothing arrived within ${WAIT}`),
    }),
  )

/** A relay client for one role, through the protocol's own `relaySocket`. */
const connect = <R extends Role>(label: string, dial: Dial<R>) =>
  Effect.gen(function* () {
    const scope = yield* Scope.fork(yield* Effect.scope)
    const base = yield* RelayUrl
    const socket = yield* relaySocket({
      role: dial.role,
      url: `${base}${dial.path}`,
      protocols: dial.protocols,
    }).pipe(
      Effect.provide(dialer(dial)),
      Scope.provide(scope),
      Effect.mapError(error =>
        dialFailure(label, `${error.reason}, ${error.detail}`),
      ),
    )
    const inbox = yield* Queue.unbounded<Heard<R>>()
    yield* Stream.runForEach(socket.events, event =>
      Queue.offer(inbox, event),
    ).pipe(Effect.forkIn(scope))
    const peer: Peer<R> = {
      label,
      send: socket.send,
      next: within(label, inbox),
      leave: Scope.close(scope, Exit.void),
    }
    return peer
  })

type RawChunk = string | Uint8Array | { readonly closeCode: number }

interface RawPeer {
  readonly send: (frame: string | Uint8Array) => Effect.Effect<void>
  readonly next: Effect.Effect<RawChunk, SmokeFailure>
}

const closeCodeOf = (error: Socket.SocketError): number =>
  error.reason._tag === 'SocketCloseError' ? error.reason.code : 1006

/**
 * A bare `effect/socket` client for the frames `relaySocket` will not send
 * (wrong direction, malformed, `ping`) and the handshakes it will not accept
 * (no version token selected).
 */
const raw = (label: string, dial: Dial<Role>) =>
  Effect.gen(function* () {
    const base = yield* RelayUrl
    const socket = yield* Socket.makeWebSocket(`${base}${dial.path}`, {
      protocols: [...dial.protocols],
    }).pipe(Effect.provide(dialer(dial)))
    const { pull } = yield* socket.reader.pipe(
      Effect.mapError(error => dialFailure(label, error.message)),
    )
    const writer = yield* socket.writer
    const inbox = yield* Queue.unbounded<RawChunk>()
    yield* Stream.fromEffectRepeat(pull).pipe(
      Stream.flattenIterable,
      Stream.runForEach(chunk => Queue.offer(inbox, chunk)),
      Effect.catchTag('SocketError', error =>
        Queue.offer(inbox, { closeCode: closeCodeOf(error) }),
      ),
      Effect.forkScoped,
    )
    const peer: RawPeer = {
      send: frame => writer.write(frame).pipe(Effect.orDie),
      next: within(label, inbox),
    }
    return peer
  })

const rawClose = (peer: RawPeer) =>
  peer.next.pipe(
    Effect.repeat({
      until: chunk => typeof chunk === 'object' && 'closeCode' in chunk,
    }),
    Effect.map(chunk =>
      typeof chunk === 'object' && 'closeCode' in chunk ? chunk.closeCode : -1,
    ),
  )

const expectMessage = (peer: Listener, label: string, expected: object) =>
  Effect.gen(function* () {
    const event = yield* peer.next
    expect(event, label).toMatchObject({ _tag: 'Control', message: expected })
  })

const expectClosed = (peer: Listener, label: string, code: number) =>
  Effect.gen(function* () {
    expect(yield* peer.next, label).toMatchObject({ _tag: 'Closed', code })
  })

const check = (label: string, ok: boolean, detail?: unknown) =>
  Effect.sync(() => expect(ok, label + ' ' + JSON.stringify(detail)).toBe(true))

const expectBytes = (peer: Listener, label: string, sent: Uint8Array) =>
  Effect.gen(function* () {
    expect(yield* peer.next, label).toEqual({ _tag: 'Console', bytes: sent })
  })

const device: BrowserMsg & { readonly _tag: 'DeviceAnnounced' } = {
  _tag: 'DeviceAnnounced',
  device: {
    _tag: 'serial',
    identity: { vendorId: 0x303a, productId: 0x1001 },
  },
}
const requestId = Schema.decodeSync(RequestId)(7)
const lease = Lease.make('0123456789abcdef')
const released: OpOutcome = { _tag: 'Released' }

interface Session {
  readonly code: Code
  readonly key: OwnerKey
  readonly ip: string
}

const session = Effect.gen(function* () {
  const bytes = yield* Effect.all(
    Array.from({ length: 23 }, () => Random.nextIntBetween(0, 256)),
  )
  return {
    code: mintCode(Uint8Array.from(bytes.slice(0, 5))),
    key: mintOwnerKey(Uint8Array.from(bytes.slice(5, 21))),
    ip: `10.${bytes[21]}.${bytes[22]}.${bytes[0]}`,
  }
})

const browserDial = (s: Session, key = s.key): Dial<'browser'> => ({
  role: 'browser',
  path: sessionPath('browser', s.code),
  protocols: browserProtocols(key),
  ip: s.ip,
  origin: ORIGIN,
})
const agentDial = (s: Session, token = agentToken): Dial<'agent'> => ({
  role: 'agent',
  path: sessionPath('agent', s.code),
  protocols: agentProtocols(token),
  ip: s.ip,
})
const browser = (label: string, s: Session, key = s.key) =>
  connect(label, browserDial(s, key))
const agent = (label: string, s: Session, token = agentToken) =>
  connect(label, agentDial(s, token))

const get = (path: string) =>
  RelayUrl.pipe(
    Effect.flatMap(base =>
      HttpClient.get(new URL(path, base.replace(/^ws/, 'http'))),
    ),
  )

const happyPath = Effect.gen(function* () {
  const s = yield* session
  const a = yield* browser('browser A', s)
  yield* expectMessage(a, 'browser A gets Welcome with an empty snapshot', {
    _tag: 'Welcome',
    role: 'browser',
    snapshot: {
      device: null,
      port: null,
      browserPresent: true,
      agentPresent: false,
    },
  })
  yield* a.send(device)

  const g = yield* agent('agent A', s)
  yield* expectMessage(g, 'late agent A sees the persisted device in Welcome', {
    _tag: 'Welcome',
    role: 'agent',
    snapshot: {
      device: device.device,
      browserPresent: true,
      agentPresent: true,
    },
  })
  yield* expectMessage(a, 'browser A hears PeerPresence agent=true', {
    _tag: 'PeerPresence',
    role: 'agent',
    present: true,
  })

  yield* a.send(device)
  yield* expectMessage(g, 'agent A receives the live DeviceAnnounced', device)

  const bytes = Uint8Array.from({ length: 256 }, (_, index) => index)
  yield* a.send({ _tag: 'Console', bytes })
  yield* expectBytes(g, 'browser to agent', bytes)
  yield* g.send({ _tag: 'Console', bytes })
  yield* expectBytes(a, 'agent to browser', bytes)

  const b = yield* browser('browser B (same key)', s)
  yield* expectMessage(b, 'browser B resumes with the agent present', {
    _tag: 'Welcome',
    role: 'browser',
    snapshot: { device: device.device, agentPresent: true },
  })
  yield* expectClosed(a, 'browser A is replaced', CloseCode.replaced)
  yield* expectMessage(g, 'agent A hears PeerPresence browser=true', {
    _tag: 'PeerPresence',
    role: 'browser',
    present: true,
  })
  yield* b.send({ _tag: 'OpResult', id: requestId, outcome: released })
  yield* expectMessage(
    g,
    'the replaced socket closing did not announce the browser gone',
    { _tag: 'OpResult', outcome: released },
  )

  const h = yield* agent('agent B (replaces A)', s)
  yield* expectClosed(g, 'agent A is replaced', CloseCode.replaced)
  yield* expectMessage(h, 'agent B gets Welcome', {
    _tag: 'Welcome',
    role: 'agent',
  })
  yield* expectMessage(b, 'browser B hears PeerPresence agent=true again', {
    _tag: 'PeerPresence',
    role: 'agent',
    present: true,
  })
  yield* h.send({ _tag: 'Op', id: requestId, op: { _tag: 'Enter', lease } })
  yield* expectMessage(b, 'agent request reaches the browser', {
    _tag: 'Op',
    op: { _tag: 'Enter', lease },
  })

  yield* h.leave
  yield* expectMessage(b, 'browser B hears PeerPresence agent=false', {
    _tag: 'PeerPresence',
    role: 'agent',
    present: false,
  })

  const i = yield* agent('agent C', s)
  yield* expectMessage(i, 'agent C gets Welcome', {
    _tag: 'Welcome',
    role: 'agent',
  })
  yield* expectMessage(b, 'browser B hears agent C', {
    _tag: 'PeerPresence',
    role: 'agent',
    present: true,
  })
  yield* b.send({ _tag: 'Bye' })
  yield* expectClosed(
    b,
    'browser Bye closes the browser with visitorDisconnected',
    CloseCode.visitorDisconnected,
  )
  yield* expectClosed(
    i,
    'agent C is closed with visitorDisconnected, no Ended message first',
    CloseCode.visitorDisconnected,
  )

  const late = yield* agent('agent after the end', s)
  yield* expectClosed(
    late,
    'an ended code is unknown to agents',
    CloseCode.notFound,
  )
})

const keepalive = Effect.gen(function* () {
  const s = yield* session
  const peer = yield* raw('browser', browserDial(s))
  yield* peer.next
  yield* peer.send(KEEPALIVE.ping)
  const pong = yield* peer.next
  yield* check(
    'ping is answered with pong on the same socket',
    pong === KEEPALIVE.pong,
    pong,
  )
})

const violations = Effect.gen(function* () {
  const cases: ReadonlyArray<{
    readonly label: string
    readonly sender: 'browser' | 'agent'
    readonly payload: string | Uint8Array
  }> = [
    {
      label: 'browser sends an agent message',
      sender: 'browser',
      payload: JSON.stringify({
        _tag: 'Op',
        id: 1,
        op: { _tag: 'Enter', lease: '0123456789abcdef' },
      }),
    },
    {
      label: 'agent sends a browser message',
      sender: 'agent',
      payload: JSON.stringify({ _tag: 'Bye' }),
    },
    {
      label: 'browser announces a device with a serialNumber',
      sender: 'browser',
      payload: JSON.stringify({
        _tag: 'DeviceAnnounced',
        device: {
          _tag: 'serial',
          identity: { vendorId: 1, productId: 2, serialNumber: 'AA:BB' },
        },
      }),
    },
    {
      label: 'an agent attempts to read past flash',
      sender: 'agent',
      payload: JSON.stringify({
        _tag: 'Op',
        id: 1,
        op: { _tag: 'Read', lease, region: { address: 0xffffff, size: 2 } },
      }),
    },
    {
      label: 'an agent includes a device identifier in an operation',
      sender: 'agent',
      payload: JSON.stringify({
        _tag: 'Op',
        id: 2,
        op: { _tag: 'Enter', lease, mac: '000000000000' },
      }),
    },
    {
      label: 'browser sends text that is not JSON',
      sender: 'browser',
      payload: 'hello',
    },
    {
      label: 'agent sends a binary frame over the limit',
      sender: 'agent',
      payload: new Uint8Array(MAX_FRAME_BYTES + 1),
    },
  ]
  for (const { label, sender, payload } of cases) {
    const s = yield* session
    const [offender, bystander] =
      sender === 'browser'
        ? yield* Effect.gen(function* () {
            const offender = yield* raw('offending browser', browserDial(s))
            yield* offender.next
            const bystander = yield* agent('agent', s)
            yield* bystander.next
            return [offender, bystander] as const
          })
        : yield* Effect.gen(function* () {
            const bystander = yield* browser('browser', s)
            yield* bystander.next
            const offender = yield* raw('offending agent', agentDial(s))
            yield* offender.next
            yield* bystander.next
            return [offender, bystander] as const
          })
    yield* offender.send(payload)
    const code = yield* rawClose(offender)
    yield* check(
      `${label}: closed with protocolViolation`,
      code === CloseCode.protocolViolation,
      code,
    )
    yield* expectMessage(
      bystander,
      `${label}: the other side only sees the sender leave`,
      { _tag: 'PeerPresence', role: sender, present: false },
    )
  }
})

const admission = Effect.gen(function* () {
  const s = yield* session
  const a = yield* browser('browser', s)
  yield* a.next

  const badToken = yield* agent('agent with a bad token', s, 'wrong')
  yield* expectClosed(badToken, 'a bad token', CloseCode.unauthorized)

  const intruder = yield* browser(
    'browser with another key',
    s,
    mintOwnerKey(new Uint8Array(16).fill(1)),
  )
  yield* expectClosed(intruder, 'a second owner key', CloseCode.codeInUse)

  const unknown = yield* agent('agent on an unclaimed code', yield* session)
  yield* expectClosed(
    unknown,
    'an agent cannot create a session',
    CloseCode.notFound,
  )

  const s2 = yield* session
  const noVersion = yield* raw('browser without a version', {
    ...browserDial(s2),
    protocols: [],
  })
  const versionCode = yield* rawClose(noVersion)
  yield* check(
    'a missing version token is refused with unsupportedVersion',
    versionCode === CloseCode.unsupportedVersion,
    versionCode,
  )

  const foreign = yield* connect('browser from a foreign origin', {
    ...browserDial(s2),
    origin: 'https://evil.example',
  })
  yield* expectClosed(foreign, 'a foreign origin', CloseCode.unauthorized)

  const noKey = yield* connect('browser without an owner key', {
    ...browserDial(s2),
    protocols: [SUBPROTOCOL],
  })
  yield* expectClosed(noKey, 'a missing owner key', CloseCode.unauthorized)

  const badCode = yield* connect('agent with a malformed code', {
    ...agentDial(s2),
    path: sessionPath('agent', s2.code).replace(s2.code, 'nope'),
  })
  yield* expectClosed(badCode, 'a malformed code', CloseCode.notFound)

  const plain = yield* get(sessionPath('agent', s.code))
  yield* check(
    'a non-upgrade request on a session path gets 426',
    plain.status === 426,
    plain.status,
  )
  const missing = yield* get('/elsewhere')
  yield* check(
    'any other path gets 404',
    missing.status === 404,
    missing.status,
  )
})

const rateLimit = Effect.gen(function* () {
  const ip = '10.9.9.9'
  const results: Array<number> = []
  for (let index = 0; index < 30; index++) {
    const s = yield* session
    const peer = yield* connect('browser', { ...browserDial(s), ip })
    const first = yield* peer.next
    results.push(first._tag === 'Closed' ? first.code : 0)
  }
  const limited = results.filter(code => code === CloseCode.rateLimited).length
  yield* check(
    'browser opens beyond the per-address ceiling are refused with rateLimited',
    limited > 0 && results.slice(0, 10).every(code => code === 0),
    results,
  )
})

export const badToken = Effect.gen(function* () {
  const s = yield* session
  const a = yield* browser('browser', s)
  yield* expectMessage(a, 'browsers are still admitted', {
    _tag: 'Welcome',
    role: 'browser',
  })
  for (const [label, token] of [
    ['the configured token', 'short-token'],
    ['an empty token', ''],
  ] as const) {
    const peer = yield* agent(`agent with ${label}`, s, token)
    yield* expectClosed(peer, `${label} is refused`, CloseCode.unauthorized)
  }
})

export const relayStories = {
  'a visitor reconnects, exchanges console bytes and ends the session':
    happyPath,
  'a quiet browser keeps its session alive': keepalive,
  'invalid traffic closes only the sender': violations,
  'the owner keeps the session when another browser or an unauthenticated agent joins':
    admission,
  'excessive session opens from one address are throttled': rateLimit,
}
