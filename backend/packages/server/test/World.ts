import { RuntimeContext } from 'alchemy'
import * as ConfigProvider from 'effect/ConfigProvider'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import * as HttpEffect from 'effect/http/HttpEffect'

import { Memory } from '@alchemy.run/better-auth'
import * as Domain from '@alchemy.run/domain'
import { Cycling, CyclingHandlers } from '@cycling/domain/Cycling.model'

import { authLayer } from '../src/Auth.ts'
import { routes } from '../src/Routes.ts'
import { SessionLive } from '../src/Session.ts'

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

export const world = (config = credentials, db = {}) =>
  SessionLive.pipe(
    Layer.provideMerge(authLayer(Redacted.make(crypto.randomUUID()))),
    Layer.provideMerge(Cycling.layer(CyclingHandlers)),
    Layer.provide(
      Layer.mergeAll(
        Memory(db),
        Domain.InMemory,
        ConfigProvider.layer(ConfigProvider.fromUnknown(config)),
      ),
    ),
  )

export const handler = Effect.map(routes, server =>
  HttpEffect.toWebHandler(
    server.fetch.pipe(Effect.provide(RuntimeContext.phantom)),
  ),
)
