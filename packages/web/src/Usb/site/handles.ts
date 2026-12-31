import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Ref from 'effect/Ref'
import * as Semaphore from 'effect/Semaphore'

import type { Adapters, PortLink, RelayLink } from './links.ts'

export interface Handle<A> {
  readonly current: Ref.Ref<Option.Option<A>>
  readonly lock: Semaphore.Semaphore
}

const handle = <A>() =>
  Effect.all({
    current: Ref.make(Option.none<A>()),
    lock: Semaphore.make(1),
  })

export class Bridge extends Context.Service<
  Bridge,
  {
    readonly adapters: Adapters
    readonly port: Handle<PortLink>
    readonly relay: Handle<RelayLink>
  }
>()('Usb/Bridge') {
  static live = (adapters: Adapters) =>
    Layer.effect(
      this,
      Effect.all({ port: handle<PortLink>(), relay: handle<RelayLink>() }).pipe(
        Effect.map(handles => ({ ...handles, adapters })),
      ),
    )
}

export const currentPort = Bridge.use(({ port }) => Ref.get(port.current))
export const currentRelay = Bridge.use(({ relay }) =>
  Ref.get(relay.current),
).pipe(Effect.flatMap(Effect.fromOption))
