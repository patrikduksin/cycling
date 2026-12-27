import { RuntimeContext } from 'alchemy'
import * as ConfigProvider from 'effect/ConfigProvider'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import * as Schema from 'effect/Schema'
import { McpClient, McpProtocol } from 'effect/ai'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import * as HttpEffect from 'effect/http/HttpEffect'
import { afterEach, assert, vi } from 'vitest'

import { Memory } from '@alchemy.run/better-auth'
import * as Domain from '@alchemy.run/domain'
import { Cycling, CyclingHandlers } from '@cycling/domain/Cycling.model'
import { RiderApi } from '@cycling/domain/RiderApi.api'
import { expect, it } from '@effect/vitest'

import { Auth, authLayer } from '../src/Auth.ts'
import { routes } from '../src/Routes.ts'
import { SessionLive } from '../src/Session.ts'
import { credentials, mockProviders, origin, signIn } from './AuthFixture.ts'

const config = ConfigProvider.fromUnknown(credentials)
const world = SessionLive.pipe(
  Layer.provideMerge(authLayer(Redacted.make(crypto.randomUUID()))),
  Layer.provideMerge(Cycling.layer(CyclingHandlers)),
  Layer.provide(
    Layer.mergeAll(Memory(), Domain.InMemory, ConfigProvider.layer(config)),
  ),
)

it.each([
  { AUTH_BASE_URL: 'http://rides.example.com' },
  { AUTH_BASE_URL: 'http://127.0.0.1:1337' },
  { AUTH_BASE_URL: 'http://[::1]:1337' },
  { AUTH_BASE_URL: 'https://127.0.0.1' },
  { AUTH_BASE_URL: 'https://rides.example.com/api/auth' },
  { GOOGLE_CLIENT_SECRET: '   ' },
  { APPLE_CLIENT_ID: '' },
])('rejects invalid OAuth configuration %j', async invalid => {
  const local = authLayer(Redacted.make(crypto.randomUUID())).pipe(
    Layer.provide(Memory()),
    Layer.provide(
      ConfigProvider.layer(
        ConfigProvider.fromUnknown({ ...credentials, ...invalid }),
      ),
    ),
  )
  const error = await Effect.runPromise(
    Auth.pipe(Effect.provide(local), Effect.flip),
  )
  expect(error._tag).toBe('ConfigError')
})

const ride = {
  rideId: '306ae780-63c6-40ca-aaa2-ff8555c5b067',
  startedAt: '2026-01-02T10:00:00.000Z',
  durationSeconds: 1800,
  distanceMeters: 9500,
}

const call = (
  token: string | null,
  name: string,
  args: Record<string, unknown>,
) =>
  Effect.gen(function* () {
    const client = yield* McpClient.McpClient
    const tools = yield* client.listTools()
    const tool = tools.find(t => t.name === 'RiderApi_' + name)
    assert.isDefined(tool)
    return yield* client.callTool({ tool, arguments: args })
  }).pipe(
    Effect.provide(
      McpClient.layerHttp({
        name: 'cycling-test',
        version: '1.0.0',
        protocol: McpProtocol.v2026_07_28,
        url: origin + '/mcp',
        headers: token ? { authorization: 'Bearer ' + token } : {},
      }).pipe(Layer.provide(FetchHttpClient.layer)),
    ),
  )

afterEach(() => vi.unstubAllGlobals())

it.live(
  'Google and Apple sessions isolate rides over MCP and sign-out revokes access',
  () =>
    Effect.gen(function* () {
      const server = yield* routes.pipe(
        Effect.provide(yield* Layer.build(world)),
      )
      const handle = HttpEffect.toWebHandler(
        server.fetch.pipe(Effect.provide(RuntimeContext.phantom)),
      )
      yield* Effect.promise(() => mockProviders(handle))
      const { token: google, cookie } = yield* Effect.promise(() =>
        signIn(handle, 'google'),
      )
      const { token: apple } = yield* Effect.promise(() =>
        signIn(handle, 'apple'),
      )
      for (const path of ['/api', '/mcp']) {
        const blocked = yield* Effect.promise(() =>
          handle(
            new Request(origin + path, {
              method: 'POST',
              headers: { cookie, origin: 'https://other.example.com' },
            }),
          ),
        )
        expect(blocked.status).toBe(403)
      }
      const me = yield* call(google, 'GetMe_ask', { input: {} })
      expect(me.structuredContent).toMatchObject({
        name: 'google',
        userId: expect.any(String),
      })
      const rpc = yield* RiderApi.clientHttp(origin + '/api').pipe(
        Effect.provide(FetchHttpClient.layer),
      )
      const { userId } = yield* rpc.GetMe({}, { headers: { cookie } })
      expect(me.structuredContent).toMatchObject({ userId })
      const saved = yield* call(google, 'RecordRide_send', { input: ride })
      expect(saved.isError).toBeFalsy()
      const receipt = yield* Schema.decodeUnknownEffect(
        Schema.Struct({ stream: Schema.String, version: Schema.Int }),
      )(saved.structuredContent)
      const read = yield* call(google, 'RideSummary_get', { key: ride.rideId })
      expect(read.structuredContent).toMatchObject({ value: ride })
      const history = yield* call(google, 'RideHistory_list', {
        key: userId,
        take: 10,
        atLeast: receipt,
      })
      expect(history.structuredContent).toMatchObject({
        entries: [{ event: ride }],
      })
      const [unsigned] = google.split('.')
      assert.isDefined(unsigned)
      for (const token of [null, unsigned, google + 'invalid', apple]) {
        const reason = token === apple ? 'RideNotFound' : 'Unauthorized'
        const denied = yield* call(token, 'RideSummary_get', {
          key: ride.rideId,
        })
        expect(denied.isError).toBe(true)
        expect(JSON.stringify(denied.content)).toContain(reason)
        const list = yield* call(token, 'RideHistory_list', { key: userId })
        expect(list.isError).toBe(true)
        expect(JSON.stringify(list.content)).toContain(reason)
      }
      const signOut = yield* Effect.promise(() =>
        handle(
          new Request(origin + '/api/auth/sign-out', {
            method: 'POST',
            headers: { origin, authorization: 'Bearer ' + google },
          }),
        ),
      )
      expect(signOut.status).toBe(200)
      expect((yield* call(google, 'GetMe_ask', { input: {} })).isError).toBe(
        true,
      )
    }).pipe(Effect.scoped),
)
