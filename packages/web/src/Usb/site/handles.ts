import * as Context from 'effect/Context'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Ref from 'effect/Ref'

import type { Adapters, PortLink, RelayLink } from './links.ts'

/** One pair of live handles per mounted page. Neither belongs in the serializable UI model. */
export class Bridge extends Context.Service<
  Bridge,
  {
    readonly adapters: Adapters
    readonly port: Ref.Ref<Option.Option<PortLink>>
    readonly relay: Ref.Ref<Option.Option<RelayLink>>
  }
>()('Usb/Bridge') {
  static live = (adapters: Adapters) =>
    Layer.effect(
      this,
      Effect.gen(function* () {
        const port = yield* Ref.make(Option.none<PortLink>())
        const relay = yield* Ref.make(Option.none<RelayLink>())
        return { adapters, port, relay }
      }),
    )
}

export const currentPort = Bridge.use(({ port }) => Ref.get(port))
export const currentRelay = Bridge.use(({ relay }) => Ref.get(relay)).pipe(
  Effect.flatMap(Effect.fromOption),
)
