import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Headers from 'effect/http/Headers'
import * as HttpServer from 'effect/http/HttpServer'
import * as RpcMiddleware from 'effect/rpc/RpcMiddleware'
import { afterEach, vi } from 'vitest'

import * as Domain from '@alchemy.run/domain'
import * as NodeHttpServer from '@effect/platform-node/NodeHttpServer'
import { expect, it } from '@effect/vitest'

import { Session } from '../../src/Account/Session.middleware.ts'
import { maxFitBytes } from '../../src/Ride/Files.ts'
import { RiderApi } from '../../src/RiderApi.api.ts'
import { fit, fitSha256 } from '../Fit.ts'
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

const files = origin + '/api/phone/rides'
const file = files + '/' + fitSha256 + '.fit'
const receipt = { sha256: fitSha256, size: fit.length }
const bearer = (token: string) => ({ authorization: 'Bearer ' + token })
const upload = (
  token: string,
  body = fit,
  headers: Record<string, string> = {},
) =>
  fetch(files, {
    method: 'POST',
    headers: {
      ...bearer(token),
      'content-type': 'application/octet-stream',
      ...headers,
    },
    body,
  })
const read = (url: string, token: string) =>
  fetch(url, { headers: bearer(token) })

it.live(
  'retries preserve the exact FIT and another rider can neither list nor fetch it by digest',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler
      yield* Effect.promise(() => mockProviders(handle))
      yield* Effect.promise(async () => {
        const owner = await signIn(handle, 'google')
        const other = await signIn(handle, 'apple')
        const created = await upload(owner.token)
        expect(created.status).toBe(201)
        expect(await created.json()).toEqual(receipt)
        const request = {
          method: 'POST',
          headers: {
            ...bearer(owner.token),
            'content-type': 'application/octet-stream',
          },
          duplex: 'half' as const,
          body: new ReadableStream<Uint8Array>({
            start(controller) {
              for (let i = 0; i < fit.length; i += 13)
                controller.enqueue(fit.slice(i, i + 13))
              controller.close()
            },
          }),
        }
        const retry = await fetch(files, request)
        expect(retry.status).toBe(200)
        expect(await retry.json()).toEqual(receipt)
        expect(await (await read(files, owner.token)).json()).toEqual({
          files: [{ ...receipt, uploaded: expect.any(String) }],
        })
        expect(await (await read(files, other.token)).json()).toEqual({
          files: [],
        })
        expect((await read(file, other.token)).status).toBe(404)
        expect((await read(files + '/bad.fit', owner.token)).status).toBe(404)
        const response = await read(file, owner.token)
        expect(response.status).toBe(200)
        expect(response.headers.get('cache-control')).toContain('no-store')
        expect(new Uint8Array(await response.arrayBuffer())).toEqual(fit)
        expect((await upload(other.token)).status).toBe(201)
        expect((await read(file, other.token)).status).toBe(200)
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'rejects invalid files and mixed credentials without storing any ride',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler
      yield* Effect.promise(() => mockProviders(handle))
      yield* Effect.promise(async () => {
        const { token, cookie } = await signIn(handle, 'google')
        for (const length of ['abc', '', '1.5', '-1', '9e1']) {
          expect(
            (await upload(token, fit, { 'content-length': length })).status,
          ).toBe(400)
        }
        const corrupt = fit.slice()
        corrupt[42] = 254
        for (const body of [
          new Uint8Array(),
          fit.slice(0, -1),
          corrupt,
          new TextEncoder().encode('{}'),
        ]) {
          expect((await upload(token, body)).status).toBe(400)
        }
        expect(
          (
            await upload(token, fit, {
              'content-length': String(maxFitBytes + 1),
            })
          ).status,
        ).toBe(413)
        expect((await upload(token, fit, { cookie })).status).toBe(401)
        expect((await fetch(files, { headers: { cookie } })).status).toBe(401)
        expect(await (await read(files, token)).json()).toEqual({ files: [] })
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

it.live(
  'the FIT header checksum can be omitted but incorrect checksums are rejected',
  () =>
    Effect.gen(function* () {
      const handle = yield* handler
      yield* Effect.promise(() => mockProviders(handle))
      yield* Effect.promise(async () => {
        const { token } = await signIn(handle, 'google')
        const bytes = fit.slice()
        bytes.set([0, 0], 12)
        expect((await upload(token, bytes)).status).toBe(400)
        bytes.set([147, 85], bytes.length - 2)
        expect((await upload(token, bytes)).status).toBe(201)
        bytes[12] = 1
        bytes.set([110, 212], bytes.length - 2)
        expect((await upload(token, bytes)).status).toBe(400)
      })
    }).pipe(Effect.scoped, Effect.provide(world())),
)

const Served = Layer.unwrap(
  Effect.map(RiderApi, api => HttpServer.serve()(api.fetch)),
).pipe(
  Layer.provideMerge(NodeHttpServer.layerTest),
  Layer.provideMerge(world()),
)

it.live(
  'signing out revokes profile, listing, download and upload access',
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
      expect((yield* rpc.GetMe({})).name).toBe('google')
      const guest = yield* RiderApi.clientHttp('')
      yield* Effect.promise(async () => {
        expect((await upload(token)).status).toBe(201)
        const response = await handle(
          new Request(origin + '/api/auth/sign-out', {
            method: 'POST',
            headers: { ...bearer(token), 'content-type': 'application/json' },
            body: '{}',
          }),
        )
        expect(response.status).toBe(200)
        expect((await read(files, token)).status).toBe(401)
        expect((await read(file, token)).status).toBe(401)
        expect((await upload(token)).status).toBe(401)
      })
      for (const client of [guest, rpc]) {
        expect((yield* Effect.flip(client.GetMe({})))._tag).toBe('Unauthorized')
      }
    }).pipe(Effect.scoped, Effect.provide(Served)),
  15000,
)
