import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Option from 'effect/Option'
import * as Stream from 'effect/Stream'
import * as Headers from 'effect/http/Headers'
import * as HttpServer from 'effect/http/HttpServer'
import * as RpcMiddleware from 'effect/rpc/RpcMiddleware'
import { afterEach, assert, vi } from 'vitest'

import * as Domain from '@alchemy.run/domain'
import * as NodeHttpServer from '@effect/platform-node/NodeHttpServer'
import { expect, it } from '@effect/vitest'

import { Session } from '../../src/Account/Session.middleware.ts'
import { RideId } from '../../src/Ride/Ride.id.ts'
import { RiderApi } from '../../src/RiderApi.api.ts'
import { mockProviders, signIn } from './AuthFixture.ts'
import { handler, origin, world } from './World.ts'

afterEach(() => vi.unstubAllGlobals())

const signedIn = (token: string) =>
  RpcMiddleware.layerClient(Session, ({ request, next }) =>
    next({
      ...request,
      headers: Headers.set(request.headers, 'authorization', 'Bearer ' + token),
    }),
  )

const riders = Effect.gen(function* () {
  const handle = yield* handler
  yield* Effect.promise(() => mockProviders(handle))
  const as = Effect.fn(function* (provider: 'google' | 'apple') {
    const { token } = yield* Effect.promise(() => signIn(handle, provider))
    const client = yield* RiderApi.clientInProcess.pipe(
      Effect.provide(signedIn(token)),
    )
    const { userId, name } = yield* client.GetMe({})
    expect(name).toBe(provider)
    return { client, userId }
  })
  const { client: owner, userId: sam } = yield* as('google')
  const { client: other, userId: alex } = yield* as('apple')
  expect(sam).not.toEqual(alex)
  return { owner, other, sam, alex }
})

const position = ({
  stream,
  version,
}: {
  stream: string
  version: number
}) => ({ stream, version })

const ride = {
  rideId: RideId.make('27ae95fb-354f-4d34-a1aa-e8923a343d05'),
  startedAt: '2026-03-01T08:00:00.123Z',
  durationSeconds: 1800,
  distanceMeters: 13500,
}
const secondId = RideId.make('4f49aa8f-3248-4865-b086-6402366bb624')

it.live(
  'hides private rides and denies foreign history even when it is empty',
  () =>
    Effect.gen(function* () {
      const { owner, other, sam, alex } = yield* riders
      expect(yield* owner.GetMe({})).toEqual({ userId: sam, name: 'google' })
      const untrusted = { ...ride, ownerId: alex }
      const first = yield* owner.RecordRide(untrusted, {
        consistency: 'strong',
      })
      expect(yield* owner.RideSummary.get(ride.rideId)).toMatchObject({
        ...ride,
        ownerId: sam,
      })
      expect(
        (yield* Effect.flip(other.RideSummary.get(ride.rideId)))._tag,
      ).toBe('RideNotFound')
      expect((yield* Effect.flip(other.RideSummary.get(secondId)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* Effect.flip(owner.RideHistory.list(alex)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* other.RideHistory.list(alex)).entries).toEqual([])
      expect(
        (yield* owner.RideHistory.list(sam, { atLeast: position(first) }))
          .entries,
      ).toHaveLength(1)
      expect((yield* Effect.flip(other.RideHistory.list(sam)))._tag).toBe(
        'RideNotFound',
      )
      expect((yield* Effect.flip(other.RideHistory.peek(sam)))._tag).toBe(
        'RideNotFound',
      )
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'a lost upload reply can be retried without leaking a receipt or duplicating a ride in history',
  () =>
    Effect.gen(function* () {
      const { owner, other, sam, alex } = yield* riders
      const options = { commandId: 'same-request' }
      const receipt = yield* owner.RecordRide(ride, options)
      expect(yield* owner.RecordRide(ride, options)).toEqual(receipt)
      expect((yield* Effect.flip(other.RecordRide(ride, options)))._tag).toBe(
        'Unauthorized',
      )
      expect(
        (yield* Effect.flip(
          owner.RecordRide({ ...ride, distanceMeters: 1 }, options),
        ))._tag,
      ).toBe('CommandIdReused')
      yield* owner.RideHistory.list(sam, { atLeast: position(receipt) })
      const theirs = yield* other.RecordRide({
        ...ride,
        rideId: RideId.make('cc6d7588-13b8-4ed1-97b8-766db774dc32'),
      })
      yield* other.RideHistory.list(alex, { atLeast: position(theirs) })
      const second = yield* owner.RecordRide({ ...ride, rideId: secondId })
      const page = yield* owner.RideHistory.list(sam, {
        take: 1,
        atLeast: position(second),
      })
      expect(page.entries.map(({ event }) => event.rideId)).toEqual([
        ride.rideId,
      ])
      assert.isNotNull(page.cursor)
      const next = yield* owner.RideHistory.list(sam, { after: page.cursor })
      expect(next.entries.map(({ event }) => event.rideId)).toEqual([secondId])
      expect(next.cursor).toBeNull()
    }).pipe(Effect.scoped, Effect.provide(world())),
)

const Served = Layer.unwrap(
  Effect.map(RiderApi, api => HttpServer.serve()(api.fetch)),
).pipe(
  Layer.provideMerge(NodeHttpServer.layerTest),
  Layer.provideMerge(world()),
)

it.live(
  'signing out ends access to ride history and uploads even with a previously valid session',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler
      yield* Effect.promise(() => mockProviders(handle))
      const { token } = yield* Effect.promise(() => signIn(handle, 'google'))
      const rpc = yield* RiderApi.client.pipe(
        Effect.provide(
          Layer.mergeAll(Domain.protocolHttp(''), signedIn(token)),
        ),
      )
      const { userId, name } = yield* rpc.GetMe({})
      expect(name).toBe('google')
      yield* rpc.RecordRide(ride, { consistency: 'strong' })
      const summary = yield* rpc.RideSummary.watch(ride.rideId).pipe(
        Stream.runHead,
      )
      expect(Option.getOrThrow(summary).state).toMatchObject(ride)
      const guest = yield* RiderApi.clientHttp('')
      const response = yield* Effect.promise(() =>
        handle(
          new Request(origin + '/api/auth/sign-out', {
            method: 'POST',
            headers: { origin, authorization: 'Bearer ' + token },
          }),
        ),
      )
      expect(response.status).toBe(200)
      for (const client of [guest, rpc]) {
        expect((yield* Effect.flip(client.GetMe({})))._tag).toBe('Unauthorized')
        expect(
          (yield* Effect.flip(client.RecordRide({ ...ride, rideId: secondId })))
            ._tag,
        ).toBe('Unauthorized')
        expect(
          (yield* Effect.flip(client.RideSummary.get(ride.rideId)))._tag,
        ).toBe('Unauthorized')
        expect((yield* Effect.flip(client.RideHistory.list(userId)))._tag).toBe(
          'Unauthorized',
        )
      }
    }).pipe(Effect.scoped, Effect.provide(Served)),
  15000,
)
