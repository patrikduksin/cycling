import { RuntimeContext } from 'alchemy'
import { Stage } from 'alchemy/Stage'
import * as ConfigProvider from 'effect/ConfigProvider'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Redacted from 'effect/Redacted'
import * as HttpEffect from 'effect/http/HttpEffect'

import { Memory } from '@alchemy.run/better-auth'
import * as Domain from '@alchemy.run/domain'

import { Auth } from '../../src/Account/Auth.ts'
import { SessionLive } from '../../src/Account/Session.ts'
import { Cycling, CyclingHandlers } from '../../src/Cycling.model.ts'
import { RideStore } from '../../src/Ride/Files.ts'
import { routes } from '../../src/Routes.ts'
import type { Store, HexSha256 } from '../../src/Sync/store.ts'

export const origin = 'https://rides.example.com'
export const publicClient = 'https://client.example.com/metadata.json'
export const credentials = {
  AUTH_BASE_URL: origin,
  GOOGLE_CLIENT_ID: 'google-test',
  GOOGLE_CLIENT_SECRET: 'test-google-secret',
  APPLE_CLIENT_ID: 'apple-test',
  APPLE_CLIENT_SECRET: 'test-apple-secret',
  MCP_CLIENT_METADATA_URLS: publicClient,
}

const memoryFiles = Layer.sync(RideStore, () => {
  const files = new Map<
    string,
    {
      bytes: Uint8Array
      stored: {
        size: number
        uploaded: Date
        sha256: HexSha256
        contentType: string
      }
    }
  >()
  const store: Store = {
    head: key =>
      Effect.sync(() => Option.fromNullishOr(files.get(key)?.stored)),
    get: key => Effect.sync(() => Option.fromNullishOr(files.get(key))),
    put: (key, bytes, meta) =>
      Effect.sync(() => {
        files.set(key, {
          bytes,
          stored: { ...meta, size: bytes.length, uploaded: new Date() },
        })
      }),
    list: prefix =>
      Effect.sync(() =>
        Array.from(files, ([key, file]) => ({ key, ...file.stored })).filter(
          f => f.key.startsWith(prefix),
        ),
      ),
    remove: key =>
      Effect.sync(() => {
        files.delete(key)
      }),
  }
  return { current: Effect.succeed(store) }
})

export const world = (
  config: Partial<typeof credentials> = credentials,
  db = {},
  stage = 'test',
) =>
  SessionLive.pipe(
    Layer.provideMerge(memoryFiles),
    Layer.provideMerge(
      Auth.layer({
        prodHost: 'rides.example.com',
        secret: Redacted.make(crypto.randomUUID()),
      }),
    ),
    Layer.provideMerge(Cycling.layer(CyclingHandlers)),
    Layer.provide(
      Layer.mergeAll(
        Memory(db),
        Domain.InMemory,
        Layer.succeed(Stage, stage),
        ConfigProvider.layer(ConfigProvider.fromUnknown(config)),
      ),
    ),
  )

export const handler = Effect.map(routes, server =>
  HttpEffect.toWebHandler(
    server.fetch.pipe(Effect.provide(RuntimeContext.phantom)),
  ),
)
