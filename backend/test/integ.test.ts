import * as Alchemy from 'alchemy'
import { expect } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Schedule from 'effect/Schedule'
import * as Schema from 'effect/Schema'
import * as Stream from 'effect/Stream'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import * as Socket from 'effect/socket/Socket'
import { WebAuthnEmulator } from 'nid-webauthn-emulator'

import * as Cloudflare from '@alchemy.run/cloudflare'
import * as DomainCloudflare from '@alchemy.run/domain/Cloudflare'
import * as Test from '@alchemy.run/test/Bun'

import Stack from '../alchemy.run.ts'
import { RideId } from '../packages/domain/src/Ride/Ride.id.ts'
import { RiderApi } from '../packages/domain/src/RiderApi.api.ts'
import { credentials } from '../packages/server/test/World.ts'

// Keep cloud deployments opt-in and separate from the dev and production stages.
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
    AUTH_BASE_URL: 'http://localhost:5180',
    ALCHEMY_TEST_DEV: '1',
    CYCLING_OTLP_TRACES_URL:
      'http://localhost:' + collector.port + '/v1/traces',
    CYCLING_OTLP_AUTHORIZATION: 'Bearer local-test',
  })
const { test, beforeAll, afterAll, deploy, destroy } = Test.make({
  providers: Layer.mergeAll(
    Cloudflare.providers(),
    DomainCloudflare.providers(),
  ),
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
  const token = result.headers.get('set-auth-token')
  if (!token) throw new Error('Missing signed session')
  return {
    authorization: 'Bearer ' + token,
    cookie: result.headers
      .getSetCookie()
      .map(s => s.split(';')[0])
      .join('; '),
  }
}

test(
  'a passkey rider records a ride over HTTP and receives its summary over WebSocket',
  Effect.gen(function* () {
    const { app } = yield* stack
    const origin = new URL(app).origin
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
    const { userId } = yield* client.GetMe({}, { headers })
    const ride = {
      rideId: RideId.make(crypto.randomUUID()),
      startedAt: '2026-03-01T08:00:00Z',
      durationSeconds: 1800,
      distanceMeters: 9500,
    }
    yield* client.RideHistory.list(userId, { headers }).pipe(
      Effect.retry({
        while: e => e._tag === 'RpcClientError',
        schedule: Schedule.spaced('1 second'),
        times: 30,
      }),
    )
    const traceId = yield* Effect.gen(function* () {
      const parent = yield* Effect.currentSpan
      yield* client.RecordRide(ride, { headers, consistency: 'strong' })
      return parent.traceId
    }).pipe(Effect.withSpan('test.recordRide'))
    const summary = yield* client.RideSummary.watch(ride.rideId).pipe(
      Stream.runHead,
      Effect.timeout('15 seconds'),
    )
    expect(Option.getOrThrow(summary).state).toMatchObject({
      ...ride,
      ownerId: userId,
    })
    if (collector) {
      yield* Effect.try(() => {
        const exported = spans()
        const send = exported.find(s => s.name.startsWith('Domain.send'))
        expect(send?.traceId).toBe(traceId)
        expect(
          exported.some(
            s =>
              s.name.startsWith('Domain.decide') && s.traceId === send?.traceId,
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
