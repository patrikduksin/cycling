import * as Alchemy from 'alchemy'
import { expect } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schedule from 'effect/Schedule'
import * as Schema from 'effect/Schema'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import * as HttpClient from 'effect/http/HttpClient'
import * as Request from 'effect/http/HttpClientRequest'
import * as Socket from 'effect/socket/Socket'
import { WebAuthnEmulator } from 'nid-webauthn-emulator'
import { mkdtemp, rm, mkdir } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import * as Test from '@alchemy.run/test/Bun'

import Stack, { providers } from '../../../alchemy.run.ts'
import { RiderApi } from '../src/RiderApi.api.ts'
import { fit, fitSha256 } from './Fit.ts'
import { agentToken, relayStories, RelayUrl } from './Relay.ts'
import { syncToken, syncStories } from './Sync.ts'
import { credentials } from './server/World.ts'

// Bun accepts handshake headers in the constructor alongside the Worker types.
declare const WebSocket: new (
  url: string,
  options: Bun.WebSocketOptions,
) => WebSocket

const live = process.env.CYCLING_TEST_CLOUD === '1'
const batches: string[] = []
const Batch = Schema.fromJsonString(
  Schema.Struct({
    resourceSpans: Schema.Array(
      Schema.Struct({
        scopeSpans: Schema.Array(
          Schema.Struct({
            spans: Schema.Array(
              Schema.Struct({ name: Schema.String, traceId: Schema.String }),
            ),
          }),
        ),
      }),
    ),
  }),
)
const spans = () =>
  batches.flatMap(batch =>
    Schema.decodeSync(Batch)(batch).resourceSpans.flatMap(resource =>
      resource.scopeSpans.flatMap(scope => scope.spans),
    ),
  )
const collector = live
  ? undefined
  : Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      async fetch(request) {
        if (request.headers.get('authorization') !== 'Bearer local-test')
          return new Response(null, { status: 403 })
        batches.push(await request.text())
        return Response.json({})
      },
    })
if (collector)
  Object.assign(process.env, credentials, {
    AUTH_BASE_URL: 'http://localhost:5173',
    ALCHEMY_TEST_DEV: '1',
    SYNC_TOKEN: syncToken,
    AGENT_TOKEN: agentToken,
    CYCLING_OTLP_TRACES_URL:
      'http://localhost:' + collector.port + '/v1/traces',
    CYCLING_OTLP_AUTHORIZATION: 'Bearer local-test',
  })
const { test, beforeAll, afterAll, deploy, destroy } = Test.make({
  providers,
  state: Alchemy.localState(),
  stage: live ? 'cycling_integ_cloud' : 'cycling_integ_local',
  dev: !live,
})
const stack = beforeAll(deploy(Stack))
afterAll(
  destroy(Stack).pipe(
    Effect.ensuring(Effect.sync(() => collector?.stop(true))),
  ),
)

const enroll = async (origin: string) => {
  const key = new WebAuthnEmulator()
  const url = origin + '/api/auth/passkey/'
  const options = await fetch(url + 'generate-register-options?context=sign-up')
  expect(options.status).toBe(200)
  const response = key.createJSON(origin, JSON.parse(await options.text()))
  const result = await fetch(url + 'verify-registration', {
    method: 'POST',
    headers: {
      origin,
      'content-type': 'application/json',
      cookie: options.headers
        .getSetCookie()
        .map(s => s.split(';')[0])
        .join('; '),
    },
    body: JSON.stringify({ response, createSession: true }),
  })
  expect(result.status).toBe(200)
  const cookie = result.headers
    .getSetCookie()
    .map(s => s.split(';')[0])
    .join('; ')
  const phone = origin + '/api/auth/phone/'
  const verifier = crypto.randomUUID() + crypto.randomUUID()
  const digest = await crypto.subtle.digest(
    'SHA-256',
    new TextEncoder().encode(verifier),
  )
  const approval = await fetch(phone + 'approve', {
    method: 'POST',
    headers: { cookie, origin, 'content-type': 'application/json' },
    body: JSON.stringify({
      code_challenge: Buffer.from(digest).toString('base64url'),
    }),
  })
  expect(approval.status).toBe(200)
  const { code } = Schema.decodeUnknownSync(
    Schema.Struct({ code: Schema.NonEmptyString }),
  )(await approval.json())
  const exchange = () =>
    fetch(phone + 'exchange', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code, code_verifier: verifier }),
    })
  const signedIn = await exchange()
  expect(signedIn.status).toBe(200)
  const token = signedIn.headers.get('set-auth-token')
  if (!token || token === result.headers.get('set-auth-token'))
    throw new Error('Missing independent phone session')
  expect((await exchange()).status).toBe(401)
  return { authorization: 'Bearer ' + token, cookie }
}

test(
  'a passkey rider signs in on the phone and syncs a single FIT across retries',
  Effect.gen(function* () {
    const { site } = yield* stack
    const origin = new URL(site).origin
    yield* Effect.tryPromise(async () => {
      const r = await fetch(origin + '/.well-known/oauth-authorization-server')
      expect(await r.json()).toMatchObject({ issuer: origin })
    }).pipe(Effect.retry({ schedule: Schedule.spaced('1 second'), times: 30 }))
    const { authorization, cookie } = yield* Effect.promise(() =>
      enroll(origin),
    )
    const headers = { authorization }
    if (collector)
      yield* Effect.promise(async () => {
        await fetch(
          origin + '/oauth/login?code=secret-marker&sig=secret-marker',
        )
        const body = JSON.stringify({
          resourceSpans: [],
          test: 'local-browser-batch',
        })
        const response = await fetch(origin + '/api/telemetry/v1/traces', {
          method: 'POST',
          headers: { cookie, origin, 'content-type': 'application/json' },
          body,
        })
        expect(response.status).toBe(200)
        expect(batches.includes(body)).toBe(true)
      })
    const client = yield* RiderApi.clientWebSocket(origin + '/api').pipe(
      Effect.provide(
        Layer.mergeAll(
          FetchHttpClient.layer,
          Layer.succeed(
            Socket.WebSocketConstructor,
            url => new WebSocket(url, { headers }),
          ),
        ),
      ),
    )
    const traceId = yield* Effect.gen(function* () {
      const parent = yield* Effect.currentSpan
      const { name } = yield* client.GetMe({}, { headers })
      expect(name).toMatch(/^Rider /)
      return parent.traceId
    }).pipe(Effect.withSpan('test.getProfile'))
    yield* Effect.promise(async () => {
      const rides = origin + '/api/phone/rides'
      const upload = () =>
        fetch(rides, {
          method: 'POST',
          headers: { ...headers, 'content-type': 'application/octet-stream' },
          body: fit,
        })
      const first = await upload()
      expect(first.status).toBe(201)
      const receipt = { sha256: fitSha256, size: fit.length }
      expect(await first.json()).toEqual(receipt)
      expect((await upload()).status).toBe(200)
      expect(await (await fetch(rides, { headers })).json()).toEqual({
        files: [{ ...receipt, uploaded: expect.any(String) }],
      })
      const download = await fetch(rides + '/' + fitSha256 + '.fit', {
        headers,
      })
      expect(download.status).toBe(200)
      expect(new Uint8Array(await download.arrayBuffer())).toEqual(fit)
    })
    if (collector) {
      yield* Effect.try(() => {
        expect(
          spans().some(
            s => s.name === 'Domain.query GetMe' && s.traceId === traceId,
          ),
        ).toBe(true)
      }).pipe(
        Effect.retry({ schedule: Schedule.spaced('100 millis'), times: 30 }),
      )
      expect(
        batches.some(
          batch =>
            batch.includes('secret-marker') ||
            batch.includes(authorization) ||
            batch.includes('Bearer local-test'),
        ),
      ).toBe(false)
    }
  }).pipe(Effect.scoped),
  { timeout: 90_000 },
)

const decodeClient = Schema.decodeUnknownSync(
  Schema.Struct({
    client_id: Schema.NonEmptyString,
    scope: Schema.String,
    resource: Schema.String,
  }),
)
const decodeCode = Schema.decodeUnknownSync(
  Schema.Struct({
    user_code: Schema.NonEmptyString,
    device_code: Schema.NonEmptyString,
  }),
)
const decodeGrant = Schema.decodeUnknownSync(
  Schema.Struct({ access_token: Schema.NonEmptyString }),
)

test(
  'a passkey phone pairs a bike, approves its device code and revokes its access',
  Effect.gen(function* () {
    const { site } = yield* stack
    const origin = new URL(site).origin
    yield* Effect.promise(async () => {
      const { authorization } = await enroll(origin)
      const auth = origin + '/api/auth'
      const phone = async (path: string, body: object) => {
        const response = await fetch(auth + '/bike/' + path, {
          method: 'POST',
          headers: { authorization, 'content-type': 'application/json' },
          body: JSON.stringify(body),
        })
        expect(response.status, path).toBe(200)
        return response.json()
      }
      const form = async (path: string, params: Record<string, string>) => {
        const response = await fetch(auth + path, {
          method: 'POST',
          body: new URLSearchParams(params),
        })
        expect(response.status, path).toBe(200)
        return response.json()
      }
      const bikes = async () => {
        const response = await fetch(auth + '/bike/list', {
          headers: { authorization },
        })
        expect(response.status).toBe(200)
        return response.json()
      }
      const client = decodeClient(await phone('pair', { name: 'VANA' }))
      const { client_id, resource } = client
      const { user_code, device_code } = decodeCode(
        await form('/device/code', client),
      )
      await phone('decision', { client_id, user_code, accept: true })
      expect(await bikes()).toEqual([])
      const { access_token } = decodeGrant(
        await form('/oauth2/token', {
          grant_type: 'urn:ietf:params:oauth:grant-type:device_code',
          client_id,
          resource,
          device_code,
        }),
      )
      const post = () =>
        fetch(resource, {
          method: 'POST',
          headers: {
            authorization: 'Bearer ' + access_token,
            'content-type': 'application/octet-stream',
          },
          body: fit,
        })
      expect((await post()).status).toBe(201)
      const file = await fetch(
        origin + '/api/phone/rides/' + fitSha256 + '.fit',
        { headers: { authorization } },
      )
      expect(file.status).toBe(200)
      expect(new Uint8Array(await file.arrayBuffer())).toEqual(fit)
      expect(await bikes()).toMatchObject([{ client_id, name: 'VANA' }])
      await phone('revoke', { client_id })
      expect(await bikes()).toEqual([])
      expect((await post()).status).toBe(401)
      expect(
        batches.some(batch =>
          [authorization, access_token, device_code, user_code].some(secret =>
            batch.includes(secret),
          ),
        ),
      ).toBe(false)
    })
  }),
  { timeout: 90000 },
)

if (!live) {
  for (const [name, story] of Object.entries(syncStories)) {
    test(
      name,
      Effect.gen(function* () {
        const { sync } = yield* stack
        const client = yield* HttpClient.HttpClient
        yield* story.pipe(
          Effect.provideService(
            HttpClient.HttpClient,
            client.pipe(
              HttpClient.mapRequest(Request.prependUrl(new URL(sync).origin)),
            ),
          ),
        )
      }),
      { timeout: 60_000 },
    )
  }

  for (const [name, story] of Object.entries(relayStories)) {
    test(
      name,
      Effect.gen(function* () {
        const { relay } = yield* stack
        yield* Effect.scoped(story).pipe(Effect.provideService(RelayUrl, relay))
      }),
      { timeout: 30_000 },
    )
  }

  const run = (args: string[], env: Record<string, string> = {}) =>
    Effect.promise(async signal => {
      const child = Bun.spawn([process.execPath, ...args], {
        env: { ...process.env, ...env },
        signal,
        stdout: 'inherit',
        stderr: 'inherit',
      })
      expect(await child.exited).toBe(0)
    })

  test(
    'a remote technician runs device commands through the paired browser',
    Effect.gen(function* () {
      const { relay, site } = yield* stack
      yield* run(['packages/dev/remote/test/e2e-relay.ts', relay], {
        ORIGIN: new URL(site).origin,
      })
    }),
    { timeout: 60_000 },
  )

  test(
    'a visitor connects in Chromium, flashes a simulated device and recovers from disconnects',
    Effect.scoped(
      Effect.gen(function* () {
        const { relay, site } = yield* stack
        const scratch = yield* Effect.acquireRelease(
          Effect.promise(() => mkdtemp(join(tmpdir(), 'cycling-usb-'))),
          dir =>
            Effect.promise(() => rm(dir, { recursive: true, force: true })),
        )
        const sim = join(scratch, 'sim.js')
        const shots = process.env.E2E_SHOTS ?? scratch
        yield* Effect.promise(() => mkdir(shots, { recursive: true }))
        yield* run([
          'build',
          'packages/web/src/Usb/flasher/test/sim/browser.ts',
          '--target=browser',
          '--format=iife',
          '--outfile=' + sim,
        ])
        yield* run(
          ['packages/dev/remote/test/e2e-page.ts', relay, new URL(site).origin],
          { E2E_SIM: sim, E2E_SHOTS: shots },
        )
      }),
    ),
    { timeout: 180_000 },
  )
}
