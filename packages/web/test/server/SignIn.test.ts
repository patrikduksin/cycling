import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import { McpClient, McpProtocol } from 'effect/ai'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import { afterEach, assert, vi } from 'vitest'

import { expect, it } from '@effect/vitest'

import { RiderApi } from '../../src/RiderApi.api.ts'
import { mockProviders, signIn, socialCallback } from './AuthFixture.ts'
import {
  grant,
  mockClient,
  authorization,
  exchange,
  resource,
} from './OAuthFixture.ts'
import { credentials, handler, origin, publicClient, world } from './World.ts'

it.live(
  'refuses to start the server with an invalid issuer or incomplete provider credentials',
  () =>
    Effect.gen(function* () {
      for (const invalid of [
        { AUTH_BASE_URL: 'http://rides.example.com' },
        { AUTH_BASE_URL: 'http://127.0.0.1:1337' },
        { AUTH_BASE_URL: 'http://[::1]:1337' },
        { AUTH_BASE_URL: 'https://127.0.0.1' },
        { AUTH_BASE_URL: 'https://rides.example.com/api/auth' },
        { GOOGLE_CLIENT_SECRET: '   ' },
        { APPLE_CLIENT_ID: '' },
      ]) {
        const result = yield* Layer.build(
          world({ ...credentials, ...invalid }),
        ).pipe(Effect.flip)
        expect(result._tag, JSON.stringify(invalid)).toBe('ConfigError')
      }
    }).pipe(Effect.scoped),
)

it.live(
  'requires each social provider to have both credentials or neither',
  () =>
    Effect.gen(function* () {
      for (const invalid of [
        { GOOGLE_CLIENT_ID: 'test' },
        { APPLE_CLIENT_SECRET: 'test' },
      ]) {
        const result = yield* Layer.build(world(invalid)).pipe(Effect.flip)
        expect(result._tag).toBe('ConfigError')
      }
    }).pipe(Effect.scoped),
)

it.live(
  'uses the production hostname for passkeys and the OAuth issuer despite local settings',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler.pipe(
        Effect.provide(
          yield* Layer.build(
            world({ AUTH_BASE_URL: 'http://localhost:5180' }, {}, 'prod'),
          ),
        ),
      )
      yield* Effect.promise(async () => {
        const metadata = await handle(
          new Request(origin + '/.well-known/oauth-authorization-server'),
        )
        expect(await metadata.json()).toMatchObject({ issuer: origin })
        const challenge = await handle(
          new Request(
            origin +
              '/api/auth/passkey/generate-register-options?context=sign-up',
          ),
        )
        expect(await challenge.json()).toMatchObject({
          rp: { id: 'rides.example.com' },
        })
      })
    }).pipe(Effect.scoped),
)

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
  const handle = yield* handler.pipe(
    Effect.provide(yield* Layer.build(world())),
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
      const rpc = yield* RiderApi.clientHttp(origin + '/api').pipe(
        Effect.provide(FetchHttpClient.layer),
      )
      const { userId } = yield* rpc.GetMe({}, { headers: { cookie } })
      expect(me.structuredContent).toEqual({ userId, name: 'google' })
      const attempt = { input: ride, commandId: 'save-ride' }
      const saved = yield* call(google, 'RecordRide_send', attempt)
      expect(saved.isError).toBeFalsy()
      const receipt = yield* Schema.decodeUnknownEffect(
        Schema.Struct({ stream: Schema.String, version: Schema.Int }),
      )(saved.structuredContent)
      expect(saved.structuredContent).toEqual(receipt)
      const retry = yield* call(google, 'RecordRide_send', attempt)
      expect(retry.structuredContent).toEqual(receipt)
      const switched = yield* call(apple, 'RecordRide_send', attempt)
      expect(switched.isError).toBe(true)
      expect(JSON.stringify(switched.content)).not.toContain(userId)
      const read = yield* call(google, 'RideSummary_get', { key: ride.rideId })
      expect(read.structuredContent).toEqual({
        value: { ...ride, ownerId: userId },
      })
      const history = yield* call(google, 'RideHistory_list', {
        key: userId,
        take: 10,
        atLeast: receipt,
      })
      expect(history.structuredContent).toEqual({
        entries: [{ event: { ...ride, ownerId: userId } }],
        cursor: null,
      })
      const filtered = yield* call(google, 'RideHistory_list', {
        key: userId,
        where: { distanceMeters: { gt: ride.distanceMeters } },
      })
      expect(filtered.structuredContent).toMatchObject({ entries: [] })
      const hidden = yield* call(google, 'RideSummary_get', {
        key: ride.rideId,
        where: { NOT: { _tag: 'RideRecorded' } },
      })
      expect(hidden.isError).toBe(true)
      const duplicate = yield* call(google, 'RecordRide_send', { input: ride })
      expect(duplicate.isError).toBe(true)
      expect(JSON.stringify(duplicate.content)).toContain('RideUnavailable')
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
        const crossSite = await fetch(origin + '/api/auth/sign-out', {
          method: 'POST',
          headers: { cookie, origin: 'https://appleid.apple.com' },
        })
        expect(crossSite.status).toBe(403)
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
          device_authorization_endpoint: origin + '/api/auth/device/code',
          grant_types_supported: [
            'authorization_code',
            'refresh_token',
            'urn:ietf:params:oauth:grant-type:device_code',
          ],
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

it.live(
  'offers passkeys without social providers and advertises only configured providers',
  () =>
    Effect.gen(function* () {
      for (const config of [
        { AUTH_BASE_URL: origin },
        {
          AUTH_BASE_URL: origin,
          APPLE_CLIENT_ID: 'apple-test',
          APPLE_CLIENT_SECRET: 'test-apple-secret',
        },
      ]) {
        const handle = yield* handler.pipe(
          Effect.provide(yield* Layer.build(world(config))),
        )
        yield* Effect.promise(async () => {
          await mockProviders(handle)
          await mockClient()
          const url = await authorization('rides:read')
          const start = await fetch(url, { headers: { accept: 'text/html' } })
          const login = new URL(start.headers.get('location') ?? '', origin)
          expect(await (await fetch(login)).json()).toEqual({
            _tag: 'Login',
            host: 'chatgpt.com',
            providers: config.APPLE_CLIENT_ID ? ['apple'] : [],
          })
          const options = await fetch(
            origin +
              '/api/auth/passkey/generate-register-options?context=sign-up',
          )
          expect(options.status).toBe(200)
        })
      }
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
        providers: ['google', 'apple'],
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

it.live(
  'rejects malformed rides at the MCP boundary before recording any history',
  () =>
    Effect.gen(function* () {
      const { handle, key } = yield* setup
      const { cookie } = yield* Effect.promise(() => signIn(handle, 'google'))
      const { access_token } = yield* Effect.promise(() => grant(cookie, key))
      for (const invalid of [
        { rideId: 'not-a-uuid' },
        { startedAt: '2026-03-01T08:00:00' },
        { startedAt: '2026-03-01T08:00:00+01:00' },
        { startedAt: '2026-02-29T08:00:00Z' },
        { startedAt: '2026-03-01T24:00:00Z' },
        { durationSeconds: 0 },
        { durationSeconds: 0.5 },
        { distanceMeters: -1 },
        { distanceMeters: 1.5 },
      ]) {
        const result = yield* call(access_token, 'RecordRide_send', {
          input: { ...ride, ...invalid },
        })
        expect(result.isError, JSON.stringify(invalid)).toBe(true)
        expect(JSON.stringify(result.content)).toContain(
          Object.keys(invalid)[0] ?? '',
        )
      }
      const rpc = yield* RiderApi.clientHttp(origin + '/api').pipe(
        Effect.provide(FetchHttpClient.layer),
      )
      const { userId } = yield* rpc.GetMe({}, { headers: { cookie } })
      expect(
        (yield* rpc.RideHistory.list(userId, { headers: { cookie } })).entries,
      ).toEqual([])
    }).pipe(Effect.scoped),
)

it.live(
  'accepts trace batches only from a signed-in browser on the app origin',
  () =>
    Effect.gen(function* () {
      const { handle } = yield* setup
      yield* Effect.promise(async () => {
        const { cookie, token } = await signIn(handle, 'apple')
        const post = (headers: Record<string, string>) =>
          handle(
            new Request(origin + '/api/telemetry/v1/traces', {
              method: 'POST',
              headers,
              body: '{"resourceSpans":[]}',
            }),
          )
        for (const headers of [
          { origin },
          { cookie },
          { origin, cookie: 'invalid' },
          { cookie, origin: 'https://other.example.com' },
          { origin, authorization: 'Bearer ' + token },
        ]) {
          expect((await post(headers)).status).toBe(403)
        }
        expect((await post({ origin, cookie })).status).toBe(200)
      })
    }).pipe(Effect.scoped),
)
