import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import { afterEach, vi } from 'vitest'

import { RideId } from '@cycling/domain/Ride/Ride.id'
import { RiderApi } from '@cycling/domain/RiderApi.api'
import { expect, it } from '@effect/vitest'

import { mockProviders, signIn } from './AuthFixture.ts'
import { grant as mcpGrant, mockClient } from './OAuthFixture.ts'
import { credentials, handler, world, origin } from './World.ts'

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

const grantType = 'urn:ietf:params:oauth:grant-type:device_code'
const upload = origin + '/api/bike/rides'
const auth = origin + '/api/auth'
const success = async (response: Response) => {
  const data: unknown = await response.json()
  expect(response.status, response.ok ? '' : JSON.stringify(data)).toBe(200)
  return data
}
const deviceCode = Schema.decodeUnknownSync(
  Schema.Struct({
    device_code: Schema.NonEmptyString,
    user_code: Schema.NonEmptyString,
    expires_in: Schema.Int,
    interval: Schema.Int,
  }),
)
const start = Effect.gen(function* () {
  const handle = yield* handler
  yield* Effect.promise(() => mockProviders(handle))
  const { token, cookie } = yield* Effect.promise(() =>
    signIn(handle, 'google'),
  )
  const phone = (path: string, body?: object, bearer = token) =>
    handle(
      new Request(auth + '/bike/' + path, {
        method: body ? 'POST' : 'GET',
        headers: {
          authorization: 'Bearer ' + bearer,
          'content-type': 'application/json',
        },
        ...(body ? { body: JSON.stringify(body) } : {}),
      }),
    )
  const form = (path: string, params: Record<string, string>) =>
    handle(
      new Request(auth + path, {
        method: 'POST',
        body: new URLSearchParams(params),
      }),
    )
  async function pair(name = 'VANA') {
    const client = Schema.decodeUnknownSync(
      Schema.Struct({
        client_id: Schema.NonEmptyString,
        scope: Schema.String,
        resource: Schema.String,
      }),
    )(await success(await phone('pair', { name })))
    expect(client.scope).toBe('rides:write offline_access')
    expect(client.resource).toBe(upload)
    return client
  }
  async function begin() {
    const client = await pair()
    const { client_id } = client
    const code = deviceCode(await success(await form('/device/code', client)))
    expect(code.interval).toBe(5)
    expect(code.expires_in).toBe(300)
    const decision = { client_id, user_code: code.user_code, accept: true }
    const poll = {
      client_id,
      device_code: code.device_code,
      grant_type: grantType,
      resource: upload,
    }
    return { client, decision, poll }
  }
  return { phone, form, handle, token, cookie, begin }
})
const tokens = Schema.decodeUnknownSync(
  Schema.Struct({
    access_token: Schema.NonEmptyString,
    refresh_token: Schema.NonEmptyString,
  }),
)
it.live(
  'issues a bike-specific offline grant after approval by its signed-in phone',
  () =>
    Effect.gen(function* () {
      const { phone, form, begin, handle, token, cookie } = yield* start
      const rpc = yield* RiderApi.clientHttp(origin + '/api').pipe(
        Effect.provide(FetchHttpClient.layer),
      )
      const { userId } = yield* rpc.GetMe({}, { headers: { cookie } })
      const ride = {
        rideId: RideId.make(crypto.randomUUID()),
        startedAt: '2026-03-01T08:00:00Z',
        distanceMeters: 9500,
        durationSeconds: 1800,
      }
      const bikeToken = yield* Effect.promise(async () => {
        const { decision, poll } = await begin()
        await success(await phone('decision', decision))
        const grant = tokens(await success(await form('/oauth2/token', poll)))
        const post = (bearer: string, input: object = ride) =>
          handle(
            new Request(upload, {
              method: 'POST',
              headers: {
                authorization: 'Bearer ' + bearer,
                'content-type': 'application/json',
              },
              body: JSON.stringify(input),
            }),
          )
        expect(await success(await phone('list'))).toEqual([
          {
            client_id: decision.client_id,
            name: 'VANA',
            created_at: expect.any(String),
          },
        ])
        expect((await handle(new Request(upload))).status).toBe(405)
        const mcp = await mcpGrant(cookie, await mockClient())
        await refused(await post(mcp.access_token))
        await refused(await post(token))
        const mcpRequest = await handle(
          new Request(origin + '/mcp', {
            method: 'POST',
            headers: { authorization: 'Bearer ' + grant.access_token },
          }),
        )
        expect(mcpRequest.status).toBe(401)

        expect(
          (
            await post(grant.access_token, {
              ...ride,
              ownerId: 'another-rider',
            })
          ).status,
        ).toBe(400)
        expect(
          (await post(grant.access_token, { ...ride, distanceMeters: -1 }))
            .status,
        ).toBe(400)
        expect((await post(grant.access_token)).status).toBe(201)
        expect((await post(grant.access_token)).status).toBe(409)
        return {
          token: grant.access_token,
          client_id: decision.client_id,
          post,
        }
      })
      const rpcDenied = yield* Effect.flip(
        rpc.GetMe(
          {},
          { headers: { authorization: 'Bearer ' + bikeToken.token } },
        ),
      )
      expect(rpcDenied._tag).toBe('Unauthorized')
      yield* Effect.promise(async () => {
        await success(await phone('revoke', { client_id: bikeToken.client_id }))
        expect((await bikeToken.post(bikeToken.token)).status).toBe(401)
        expect(await success(await phone('list'))).toEqual([])
      })
      expect(
        yield* rpc.RideSummary.get(ride.rideId, { headers: { cookie } }),
      ).toMatchObject({ ...ride, ownerId: userId })
    }).pipe(Effect.scoped, Effect.provide(world())),
)
const refused = async (response: Response, error?: string) => {
  expect(response.status).toBeGreaterThanOrEqual(400)
  expect(response.status).toBeLessThan(500)
  if (error) expect(await response.json()).toMatchObject({ error })
}

it.live(
  'requires the phone session and the code from its own bike, and honors denial',
  () =>
    Effect.gen(function* () {
      const { handle, phone, begin, form, cookie } = yield* start
      yield* Effect.promise(async () => {
        const other = await signIn(handle, 'apple')
        const a = await begin()
        const b = await begin()
        expect(await success(await phone('list'))).toEqual([])
        await refused(await phone('pair', { name: 'bike' }, 'invalid'))
        await refused(
          await handle(
            new Request(auth + '/bike/decision', {
              method: 'POST',
              headers: { cookie, origin, 'content-type': 'application/json' },
              body: JSON.stringify(a.decision),
            }),
          ),
        )
        await refused(
          await phone('decision', a.decision, other.token),
          'access_denied',
        )
        await refused(
          await phone('decision', {
            ...a.decision,
            user_code: b.decision.user_code,
          }),
          'invalid_grant',
        )
        await refused(
          await phone('revoke', { client_id: a.client.client_id }, other.token),
        )
        expect(
          await success(await phone('list', undefined, other.token)),
        ).toEqual([])
        for (const path of [
          '/device/approve',
          '/device/deny',
          '/device/token',
        ]) {
          const res = await handle(
            new Request(auth + path, {
              method: 'POST',
              headers: { cookie, origin, 'content-type': 'application/json' },
              body: JSON.stringify({
                ...a.poll,
                userCode: a.decision.user_code,
              }),
            }),
          )
          expect(res.status).toBe(404)
        }
        expect(
          (
            await handle(
              new Request(auth + '/device?user_code=' + a.decision.user_code, {
                headers: { cookie },
              }),
            )
          ).status,
        ).toBe(404)
        await success(await phone('decision', { ...a.decision, accept: false }))
        await refused(await phone('decision', a.decision), 'invalid_grant')
        await refused(await form('/oauth2/token', a.poll), 'access_denied')
        expect(await success(await phone('list'))).toEqual([])
        await refused(
          await form('/oauth2/token', b.poll),
          'authorization_pending',
        )
        await refused(await form('/oauth2/token', b.poll), 'slow_down')
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'bounds the device grant to one client, the upload audience and write scope',
  () =>
    Effect.gen(function* () {
      const { phone, form, begin } = yield* start
      yield* Effect.promise(async () => {
        const { client, decision, poll } = await begin()
        for (const overrides of [
          { client_id: 'unknown' },
          { user_id: 'other' },
          { resource: origin + '/mcp' },
          { resource: '' },
          { scope: 'rides:read offline_access' },
          { scope: '' },
        ])
          await refused(await form('/device/code', { ...client, ...overrides }))
        await success(await phone('decision', decision))
        await refused(await phone('decision', decision), 'invalid_grant')
        await refused(
          await form('/oauth2/token', { ...poll, client_id: 'other' }),
        )
        const grant = tokens(await success(await form('/oauth2/token', poll)))
        await refused(await form('/oauth2/token', poll), 'invalid_grant')
        await refused(
          await phone('pair', { name: 'other' }, grant.access_token),
        )
        const refresh = {
          grant_type: 'refresh_token',
          client_id: client.client_id,
          refresh_token: grant.refresh_token,
          resource: upload,
        }
        await refused(
          await form('/oauth2/token', {
            ...refresh,
            resource: origin + '/mcp',
          }),
          'invalid_target',
        )
        await refused(
          await form('/oauth2/token', { ...refresh, scope: 'rides:read' }),
        )
        const rotated = tokens(
          await success(await form('/oauth2/token', refresh)),
        )
        expect(rotated.refresh_token).not.toBe(grant.refresh_token)
        await success(await phone('revoke', { client_id: client.client_id }))
        await refused(
          await form('/oauth2/token', {
            ...refresh,
            refresh_token: rotated.refresh_token,
          }),
        )
        await refused(await form('/device/code', client))
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'expires device codes and the pairing window without granting access',
  () =>
    Effect.gen(function* () {
      const { phone, form, begin } = yield* start
      yield* Effect.promise(async () => {
        vi.useFakeTimers({ toFake: ['Date'] })
        const { client, decision, poll } = await begin()
        const now = Date.now()
        vi.setSystemTime(now + 301000)
        await refused(await phone('decision', decision), 'invalid_grant')
        await refused(await form('/oauth2/token', poll), 'expired_token')
        vi.setSystemTime(now + 601000)
        await refused(await form('/device/code', client), 'invalid_client')
        expect(await success(await phone('list'))).toEqual([])
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'allows one decision per pairing and keeps other bikes connected after revocation',
  () =>
    Effect.gen(function* () {
      const { phone, form, begin } = yield* start
      yield* Effect.promise(async () => {
        const a = await begin()
        const b = await begin()
        const second = deviceCode(
          await success(await form('/device/code', a.client)),
        )
        await success(await phone('decision', a.decision))
        await refused(
          await phone('decision', {
            ...a.decision,
            user_code: second.user_code,
          }),
          'access_denied',
        )
        await success(await phone('decision', b.decision))
        await success(await phone('revoke', { client_id: a.client.client_id }))
        await refused(await form('/oauth2/token', a.poll))
        tokens(await success(await form('/oauth2/token', b.poll)))
        expect(await success(await phone('list'))).toMatchObject([
          { client_id: b.client.client_id },
        ])
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'recovers the same approval after an interrupted code write without listing a phantom bike',
  () => {
    const db: { deviceCode: Array<{ status: string }> } = { deviceCode: [] }
    return Effect.gen(function* () {
      const { phone, form, begin } = yield* start
      yield* Effect.promise(async () => {
        const { decision, poll } = await begin()
        const [code] = db.deviceCode
        if (!code) throw new Error('Missing device code')
        Object.freeze(code)
        const failed = await phone('decision', decision)
        expect(failed.status).toBe(500)
        db.deviceCode[0] = { ...code }
        await refused(
          await phone('decision', { ...decision, accept: false }),
          'access_denied',
        )
        expect(await success(await phone('list'))).toEqual([])
        await success(await phone('decision', decision))
        tokens(await success(await form('/oauth2/token', poll)))
        expect(await success(await phone('list'))).toMatchObject([
          { client_id: decision.client_id },
        ])
      })
    }).pipe(Effect.scoped, Effect.provide(world(credentials, db)))
  },
)
