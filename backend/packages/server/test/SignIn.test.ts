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
import {
  credentials,
  mockProviders,
  origin,
  signIn,
  socialCallback,
} from './AuthFixture.ts'
import {
  grant,
  mockClient,
  publicClient,
  authorization,
  exchange,
  resource,
} from './OAuthFixture.ts'

const config = ConfigProvider.fromUnknown({
  ...credentials,
  MCP_CLIENT_METADATA_URLS: publicClient,
})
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
    expect(tool._meta).toMatchObject({
      securitySchemes: [
        {
          type: 'oauth2',
          scopes: [name === 'RecordRide_send' ? 'rides:write' : 'rides:read'],
        },
      ],
    })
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

const setup = Effect.gen(function* () {
  const server = yield* routes.pipe(Effect.provide(yield* Layer.build(world)))
  const handle = HttpEffect.toWebHandler(
    server.fetch.pipe(Effect.provide(RuntimeContext.phantom)),
  )
  yield* Effect.promise(() => mockProviders(handle))
  const key = yield* Effect.promise(mockClient)
  return { handle, key }
})

afterEach(() => vi.unstubAllGlobals())

it.live(
  'MCP OAuth grants isolate Google and Apple riders while RPC uses browser sessions',
  () =>
    Effect.gen(function* () {
      const { handle, key } = yield* setup
      const { token: session, cookie } = yield* Effect.promise(() =>
        signIn(handle, 'google'),
      )
      const { cookie: appleCookie } = yield* Effect.promise(() =>
        signIn(handle, 'apple'),
      )
      const { access_token: google } = yield* Effect.promise(() =>
        grant(cookie, key),
      )
      const { access_token: apple } = yield* Effect.promise(() =>
        grant(appleCookie, key),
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
      const [unsigned] = session.split('.')
      assert.isDefined(unsigned)
      for (const token of [null, unsigned, session, google + 'invalid']) {
        const denied = yield* Effect.result(
          call(token, 'GetMe_ask', { input: {} }),
        )
        expect(denied._tag).toBe('Failure')
      }
      const denied = yield* call(apple, 'RideSummary_get', {
        key: ride.rideId,
      })
      expect(denied.isError).toBe(true)
      expect(JSON.stringify(denied.content)).toContain('RideNotFound')
      const list = yield* call(apple, 'RideHistory_list', { key: userId })
      expect(list.isError).toBe(true)
      expect(JSON.stringify(list.content)).toContain('RideNotFound')
      const signOut = yield* Effect.promise(() =>
        handle(
          new Request(origin + '/api/auth/sign-out', {
            method: 'POST',
            headers: { origin, authorization: 'Bearer ' + session },
          }),
        ),
      )
      expect(signOut.status).toBe(200)
      expect(
        (yield* Effect.result(rpc.GetMe({}, { headers: { cookie } })))._tag,
      ).toBe('Failure')
    }).pipe(Effect.scoped),
)

it.live(
  'advertises only CIMD and rejects sessions, anonymous access and legacy registration',
  () =>
    Effect.gen(function* () {
      const { handle } = yield* setup
      yield* Effect.promise(async () => {
        const { cookie } = await signIn(handle, 'google')
        const response = await fetch(resource, {
          method: 'POST',
          headers: { cookie },
        })
        expect(response.status).toBe(401)
        const metadata = origin + '/.well-known/oauth-protected-resource/mcp'
        expect(response.headers.get('www-authenticate')).toContain(
          'resource_metadata="' + metadata + '"',
        )
        expect(await (await fetch(metadata)).json()).toMatchObject({
          resource,
          authorization_servers: [origin],
          scopes_supported: ['rides:read', 'rides:write'],
        })
        const server = await (
          await fetch(origin + '/.well-known/oauth-authorization-server')
        ).json()
        expect(server).toMatchObject({
          issuer: origin,
          client_id_metadata_document_supported: true,
          authorization_response_iss_parameter_supported: true,
          code_challenge_methods_supported: ['S256'],
          token_endpoint_auth_methods_supported: ['none', 'private_key_jwt'],
          grant_types_supported: ['authorization_code', 'refresh_token'],
        })
        expect(server).not.toHaveProperty('registration_endpoint')
        const register = await fetch(origin + '/api/auth/oauth2/register', {
          method: 'POST',
          headers: { origin, cookie, 'content-type': 'application/json' },
          body: JSON.stringify({ redirect_uris: [origin + '/callback'] }),
        })
        expect(register.status).toBeGreaterThanOrEqual(400)
      })
    }).pipe(Effect.scoped),
)

it.live('resumes OAuth through social sign-in and honors denial', () =>
  Effect.gen(function* () {
    const { handle } = yield* setup
    yield* Effect.promise(async () => {
      const url = await authorization('rides:read')
      const start = await fetch(url, { headers: { accept: 'text/html' } })
      const login = new URL(start.headers.get('location') ?? '', origin)
      expect(login.pathname).toBe('/oauth/login')
      expect(await (await fetch(login)).json()).toEqual({
        _tag: 'Login',
        host: 'chatgpt.com',
      })
      const signedIn = await socialCallback(handle, 'google', undefined, login)
      const consent = new URL(signedIn.headers.get('location') ?? '', origin)
      expect(consent.pathname).toBe('/oauth/consent')
      const cookie = signedIn.headers
        .getSetCookie()
        .map(c => c.split(';')[0])
        .join('; ')
      expect((await fetch(consent)).status).toBe(401)
      const view = await fetch(consent, { headers: { cookie } })
      expect(view.headers.get('cache-control')).toBe('no-store')
      expect(await view.json()).toEqual({
        _tag: 'Consent',
        host: 'chatgpt.com',
        name: expect.any(String),
        permissions: ['Read your rider profile and ride summaries'],
      })
      const decision = await fetch(origin + '/api/auth/oauth2/consent', {
        method: 'POST',
        headers: { cookie, origin, 'content-type': 'application/json' },
        body: JSON.stringify({
          accept: false,
          oauth_query: consent.search.slice(1),
        }),
      })
      const callback = new URL((await decision.json<{ url: string }>()).url)
      expect(callback.searchParams.get('error')).toBe('access_denied')
      expect(callback.searchParams.get('iss')).toBe(origin)
      expect(callback.searchParams.has('code')).toBe(false)
      consent.searchParams.set('scope', 'rides:write')
      expect((await fetch(consent, { headers: { cookie } })).status).toBe(400)
    })
  }).pipe(Effect.scoped),
)

it.live('refreshes a read-only token without granting write access', () =>
  Effect.gen(function* () {
    const { handle, key } = yield* setup
    const token = yield* Effect.promise(async () => {
      const { cookie } = await signIn(handle, 'google')
      const grantResult = await grant(cookie, key, 'rides:read offline_access')
      const response = await exchange(key, {
        grant_type: 'refresh_token',
        refresh_token: grantResult.refresh_token,
      })
      expect(response.status).toBe(200)
      const refreshed = await response.json<{
        access_token: string
        refresh_token: string
      }>()
      expect(refreshed.refresh_token).not.toBe(grantResult.refresh_token)
      return refreshed.access_token
    })
    expect((yield* call(token, 'GetMe_ask', { input: {} })).isError).toBeFalsy()
    // The transport must reject a read header paired with a write payload.
    const mismatched = yield* Effect.promise(() =>
      fetch(resource, {
        method: 'POST',
        headers: {
          authorization: 'Bearer ' + token,
          'content-type': 'application/json',
          accept: 'application/json, text/event-stream',
          'mcp-method': 'tools/call',
          'mcp-name': 'RiderApi_GetMe_ask',
          'mcp-protocol-version': '2026-07-28',
        },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          method: 'tools/call',
          params: {
            name: 'RiderApi_RecordRide_send',
            arguments: { input: ride },
            _meta: {
              'io.modelcontextprotocol/protocolVersion': '2026-07-28',
              'io.modelcontextprotocol/clientCapabilities': {},
            },
          },
        }),
      }),
    )
    expect(mismatched.status).toBe(400)
    const denied = yield* Effect.result(
      call(token, 'RecordRide_send', { input: ride }),
    )
    expect(denied).toMatchObject({
      _tag: 'Failure',
      failure: { reason: { status: 403 } },
    })
  }).pipe(Effect.scoped),
)

it.live('requires PKCE, a trusted client document and the MCP resource', () =>
  Effect.gen(function* () {
    yield* setup
    yield* Effect.promise(async () => {
      const url = new URL(await authorization('rides:read'))
      const rejected = async (target: URL) => {
        const response = await fetch(target, {
          headers: { accept: 'text/html' },
        })
        const location = new URL(response.headers.get('location') ?? '', origin)
        expect(location.searchParams.has('code')).toBe(false)
        return location
      }
      const other = new URL(url)
      other.searchParams.set('client_id', publicClient)
      other.searchParams.set(
        'redirect_uri',
        'https://client.example.com/callback',
      )
      const start = await fetch(other, { headers: { accept: 'text/html' } })
      expect(
        new URL(start.headers.get('location') ?? '', origin).pathname,
      ).toBe('/oauth/login')
      const wrongResource = new URL(url)
      wrongResource.searchParams.set('resource', origin + '/api')
      expect((await rejected(wrongResource)).searchParams.get('error')).toBe(
        'invalid_target',
      )

      const unknown = new URL(url)
      unknown.searchParams.set(
        'client_id',
        'https://other.example.com/client.json',
      )
      const blocked = await fetch(unknown, { headers: { accept: 'text/html' } })
      expect(blocked.status).toBe(400)
      expect(await blocked.json()).toMatchObject({ error: 'invalid_client' })

      url.searchParams.delete('code_challenge')
      url.searchParams.delete('code_challenge_method')
      const noProof = await rejected(url)
      expect(noProof.searchParams.get('error')).toBe('invalid_request')
      expect(noProof.searchParams.get('iss')).toBe(origin)
    })
  }).pipe(Effect.scoped),
)
