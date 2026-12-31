import * as Duration from 'effect/Duration'
import * as Effect from 'effect/Effect'
import * as Match from 'effect/Match'
import * as Option from 'effect/Option'
import * as Predicate from 'effect/Predicate'
import * as Ref from 'effect/Ref'
import type * as Scope from 'effect/Scope'
import * as Stream from 'effect/Stream'
import { Subscription } from 'effect/ui'

import type { Entry } from '../flasher/Flasher.ts'
import type { SerialIdentity } from '../protocol/device.ts'
import { type Binary } from '../protocol/frames.ts'
import type { Baud, RequestId } from '../protocol/ids.ts'
import { type BrowserMsg } from '../protocol/messages.ts'
import { type Lease, OP_PROGRESS_MS } from '../protocol/ops.ts'
import { deviceToRelay, relayToDevice } from './dataplane.ts'
import { acquireFlasher } from './flasher/acquire.ts'
import { runOp } from './flasher/run.ts'
import { Bridge, currentPort, currentRelay } from './handles.ts'
import {
  headState,
  holdExpiry,
  isHold,
  waitingOps as waitingOpsOf,
} from './holder.ts'
import {
  type Adapters,
  EntryFailed,
  type PortLink,
  type ReacquireTimeout,
  type SerialOpenRefused,
} from './links.ts'
import { Message } from './message.ts'
import {
  type Model,
  Relay,
  type RunnableOp,
  type Session,
  agentHere,
  livePage,
  livePort,
} from './model.ts'
import { REACQUIRE } from './policy.ts'

/**
 * The console needs the baud; the flasher opens the port itself and needs
 * the entry. A change of tag, attempt or entry re-keys the one port
 * resource, so the old holder closes before the new one opens.
 */
type PortRequirement = {
  readonly identity: SerialIdentity
  readonly attempt: number
} & (
  | { readonly _tag: 'Console'; readonly baud: Baud }
  | { readonly _tag: 'Flasher'; readonly entry: Entry }
)

type RelayRequirement = Session & { readonly attempt: number }

/**
 * The port is held for as long as the page is live on a serial device that has
 * not failed. Ending the session turns this into None, which is the whole
 * disconnect: the runtime closes the port, or the flasher session.
 */
export const portRequirement = (model: Model): Option.Option<PortRequirement> =>
  livePort(model).pipe(
    Option.filter(port => port.state._tag !== 'Failed'),
    Option.map(({ identity, baud, attempt, state }) =>
      isHold(state)
        ? { _tag: 'Flasher', identity, attempt, entry: state.entry }
        : { _tag: 'Console', identity, baud, attempt },
    ),
  )

/** The socket is held while dialing, joined or leaving; backoff and the end of the session release it. */
export const relayRequirement = (
  model: Model,
): Option.Option<RelayRequirement> =>
  livePage(model).pipe(
    Option.filter(({ relay }) => !Relay.guards.Backoff(relay)),
    Option.map(({ session, relay }) => ({
      code: session.code,
      ownerKey: session.ownerKey,
      attempt: relay.attempt,
    })),
  )

/** Present only while the console has the port Open: the attempt that opened it, so a stale stream can be told apart. */
export const openPortAttempt = (model: Model): Option.Option<number> =>
  livePort(model).pipe(
    Option.filter(port => port.state._tag === 'Open'),
    Option.map(port => port.attempt),
  )

/** Present while the flasher holds the port, for the stream that reports it lost. */
export const flashingAttempt = (model: Model): Option.Option<number> =>
  livePort(model).pipe(
    Option.filter(port => port.state._tag === 'Flashing'),
    Option.map(port => port.attempt),
  )

/** Present while the socket is joined or leaving, so control keeps flowing while the port is gone. */
export const joinedRelayAttempt = (model: Model): Option.Option<number> =>
  livePage(model).pipe(
    Option.map(live => live.relay),
    Option.filter(
      relay => Relay.guards.Joined(relay) || Relay.guards.Leaving(relay),
    ),
    Option.map(relay => relay.attempt),
  )

interface RunningOp {
  readonly attempt: number
  readonly id: RequestId
  readonly op: RunnableOp
}

/** The head of the queue, while the flasher holds the port and nothing waits for the visitor. */
export const runningOp = (model: Model): Option.Option<RunningOp> =>
  livePage(model).pipe(
    Option.flatMap(live =>
      livePort(model).pipe(
        Option.flatMap(port => {
          const state = headState(port, live.writesAllowed)
          return state._tag === 'Running'
            ? Option.some({
                attempt: port.attempt,
                id: state.head.id,
                op: state.head.op,
              })
            : Option.none()
        }),
      ),
    ),
  )

/**
 * Every queued op that is not running: waiting for the flasher to enter,
 * for the console to come back, for the visitor's Allow, or behind the
 * running op. The agent still hears each is alive.
 */
export const waitingOps = (
  model: Model,
): ReadonlyArray<{ readonly id: RequestId; readonly total: number }> =>
  livePage(model).pipe(
    Option.flatMap(live =>
      livePort(model).pipe(
        Option.map(port =>
          waitingOpsOf(port, live.writesAllowed).map(({ id, total }) => ({
            id,
            total,
          })),
        ),
      ),
    ),
    Option.getOrElse(() => []),
  )

interface HoldExpiry {
  readonly attempt: number
  readonly lease: Lease
  readonly after: number
}

/** When an unattended hold gives the device back, if it does; see `holdExpiry`. */
export const holdExpiryOf = (model: Model): Option.Option<HoldExpiry> =>
  livePage(model).pipe(
    Option.flatMap(live =>
      livePort(model).pipe(
        Option.flatMap(port =>
          holdExpiry(port, live.writesAllowed, agentHere(live)),
        ),
      ),
    ),
  )

const acquirePort = (
  adapters: Adapters,
  requirement: PortRequirement,
): Effect.Effect<
  PortLink,
  EntryFailed | SerialOpenRefused | ReacquireTimeout,
  Scope.Scope
> =>
  Match.value(requirement).pipe(
    Match.withReturnType<
      Effect.Effect<
        PortLink,
        EntryFailed | SerialOpenRefused | ReacquireTimeout,
        Scope.Scope
      >
    >(),
    Match.tagsExhaustive({
      Console: ({ identity, baud, attempt }) =>
        adapters.serial
          .acquire({
            identity,
            baud,
            waitMs: attempt === 0 ? 0 : REACQUIRE.timeoutMs,
          })
          .pipe(Effect.map((link): PortLink => ({ _tag: 'Console', link }))),
      Flasher: ({ identity, entry }) =>
        acquireFlasher(adapters, { identity, entry }),
    }),
  )

// A Subscription owns the handle's scope. Re-keying closes the old stream
// before opening the same physical port for the next holder.
const hold = <A, E>(
  ref: Ref.Ref<Option.Option<A>>,
  acquire: Effect.Effect<A, E, Scope.Scope>,
  opened: (link: A) => Message,
  failed: (error: E) => Message,
): Stream.Stream<Message> =>
  Stream.unwrap(
    acquire.pipe(
      Effect.flatMap(link =>
        Effect.acquireRelease(Ref.set(ref, Option.some(link)), () =>
          Ref.set(ref, Option.none()),
        ).pipe(
          Effect.as(
            Stream.make(opened(link)).pipe(Stream.concat(Stream.never)),
          ),
        ),
      ),
      Effect.catch(error => Effect.succeed(Stream.make(failed(error)))),
    ),
  )

const portStream = (requirement: PortRequirement) =>
  Stream.unwrap(
    Effect.map(Bridge, ({ adapters, port }) =>
      hold(
        port,
        acquirePort(adapters, requirement),
        link =>
          link._tag === 'Console'
            ? Message.OpenedPort()
            : Message.EnteredFlasher({ layout: link.layout }),
        error =>
          error instanceof EntryFailed
            ? Message.FailedEntry({
                reason: error.reason,
                detail: error.detail,
              })
            : Message.FailedPort({
                reason: Predicate.isTagged(error, 'ReacquireTimeout')
                  ? 'reacquireTimeout'
                  : 'openRefused',
              }),
      ),
    ),
  )

const relayStream = ({ code, ownerKey }: RelayRequirement) =>
  Stream.unwrap(
    Effect.map(Bridge, ({ adapters, relay }) =>
      hold(
        relay,
        Effect.fromOption(adapters.relay).pipe(
          Effect.flatMap(adapter => adapter.dial({ code, ownerKey })),
        ),
        () => Message.JoinedRelay(),
        () => Message.FailedDialRelay(),
      ),
    ),
  )

const sendToRelay = (item: Binary | BrowserMsg) =>
  currentRelay.pipe(
    Effect.flatMap(relay => relay.send(item)),
    Effect.orElseSucceed(() => false),
  )

const portAs = <T extends PortLink['_tag']>(tag: T) =>
  currentPort.pipe(
    Effect.map(
      Option.filter(
        (link): link is Extract<PortLink, { readonly _tag: T }> =>
          link._tag === tag,
      ),
    ),
  )

const whenHeld = <T extends PortLink['_tag'], A>(
  tag: T,
  stream: (
    link: Extract<PortLink, { readonly _tag: T }>,
  ) => Stream.Stream<A, never, Bridge>,
): Stream.Stream<A, never, Bridge> =>
  Stream.unwrap(
    portAs(tag).pipe(
      Effect.map(Option.match({ onNone: () => Stream.empty, onSome: stream })),
    ),
  )

const receive = (attempt: number) =>
  Stream.unwrap(
    currentRelay.pipe(
      Effect.map(relay =>
        relayToDevice({
          events: relay.events,
          attempt,
          write: bytes =>
            portAs('Console').pipe(
              Effect.flatMap(
                Option.match({
                  onNone: () => Effect.succeed(false),
                  onSome: ({ link }) =>
                    link.write(bytes).pipe(
                      Effect.as(true),
                      Effect.orElseSucceed(() => false),
                    ),
                }),
              ),
            ),
          deliver: frame =>
            portAs('Flasher').pipe(
              Effect.flatMap(
                Option.match({
                  onNone: () => Effect.void,
                  onSome: ({ inbox }) => inbox.offer(frame),
                }),
              ),
            ),
        }),
      ),
      Effect.orElseSucceed(() => Stream.empty),
    ),
  )

export const subscriptions = (model: Model) => {
  const port = Option.getOrUndefined(portRequirement(model))
  const relay = Option.getOrUndefined(relayRequirement(model))
  const opened = openPortAttempt(model)
  const joined = joinedRelayAttempt(model)
  const running = Option.getOrUndefined(runningOp(model))
  const waiting = waitingOps(model)
  const expiry = Option.getOrUndefined(holdExpiryOf(model))
  const flashing = flashingAttempt(model)
  return [
    port &&
      Subscription.make(
        'port',
        [
          port._tag,
          port.identity.vendorId,
          port.identity.productId,
          port.attempt,
          port._tag === 'Console' ? port.baud : port.entry,
        ],
        () => portStream(port),
      ),
    relay &&
      Subscription.make('relay', [relay.code, relay.attempt], () =>
        relayStream(relay),
      ),
    Option.isSome(opened) &&
      Subscription.make('deviceToRelay', opened.value, attempt =>
        whenHeld('Console', ({ link }) =>
          deviceToRelay({
            input: link.input,
            attempt,
            send: bytes => sendToRelay({ _tag: 'Console', bytes }),
          }),
        ),
      ),
    Option.isSome(joined) &&
      Subscription.make('relayToDevice', joined.value, receive),
    running &&
      Subscription.make(
        'opRunner',
        [running.attempt, running.id, running.op.lease],
        () =>
          whenHeld('Flasher', ({ session, inbox }) =>
            runOp({ ...running, session, inbox, send: sendToRelay }),
          ),
      ),
    waiting.length > 0 &&
      Subscription.make(
        'opWaiting',
        waiting.flatMap(({ id, total }) => [id, total]),
        () =>
          Stream.tick(Duration.millis(OP_PROGRESS_MS)).pipe(
            Stream.mapEffect(() =>
              Effect.forEach(
                waiting,
                ({ id, total }) =>
                  sendToRelay({ _tag: 'OpProgress', id, done: 0, total }),
                { discard: true },
              ),
            ),
            Stream.drain,
          ),
      ),
    expiry &&
      Subscription.make(
        'holdExpiry',
        [expiry.attempt, expiry.lease, expiry.after],
        () =>
          Stream.fromEffect(
            Effect.sleep(Duration.millis(expiry.after)).pipe(
              Effect.as(Message.ExpiredHold(expiry)),
            ),
          ),
      ),
    Option.isSome(flashing) &&
      Subscription.make('flasherLost', flashing.value, attempt =>
        whenHeld('Flasher', ({ session }) =>
          Stream.fromEffect(
            session.lost.pipe(Effect.as(Message.LostPort({ attempt }))),
          ),
        ),
      ),
  ]
}
