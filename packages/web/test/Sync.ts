import { expect } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Schema from 'effect/Schema'
import * as Stream from 'effect/Stream'
import * as HttpBody from 'effect/http/HttpBody'
import * as HttpClient from 'effect/http/HttpClient'
import * as Request from 'effect/http/HttpClientRequest'

export const syncToken = 'local-integration-sync-test-token'
const receipt = Schema.decodeUnknownEffect(
  Schema.Struct({
    name: Schema.String,
    size: Schema.Finite,
    sha256: Schema.String,
  }),
)

const phone = Effect.map(
  HttpClient.HttpClient,
  HttpClient.mapRequest(Request.bearerToken(syncToken)),
)

const upload = Effect.gen(function* () {
  const client = yield* phone
  const name = crypto.randomUUID().padEnd(96, 'a')
  for (const [kind, suffix, size] of [
    ['rides', 'fit', 70_000],
    ['traces', 'trace', 30_000_000],
    ['logs', 'jsonl', 200],
  ] as const) {
    const path = `/v1/${kind}/${name}.${suffix}`
    const body = HttpBody.uint8Array(new Uint8Array(size).fill(42))
    expect((yield* client.head(path)).status).toBe(404)
    const created = yield* client.put(path, { body })
    expect(created.status).toBe(201)
    const stored = yield* receipt(yield* created.json)
    expect(stored).toMatchObject({ name, size })
    expect((yield* client.put(path, { body })).status).toBe(200)
    const head = yield* client.head(path)
    expect(head.headers.etag).toBe(`"${stored.sha256}"`)
    const listing = yield* client.get(`/v1/${kind}`)
    expect(yield* listing.json).toMatchObject({
      [kind]: expect.arrayContaining([
        expect.objectContaining({ name, size, uploaded: expect.any(String) }),
      ]),
    })
    expect(
      (yield* client.put(path, { body: HttpBody.text('corrected') })).status,
    ).toBe(201)
    const read = yield* client.get(path)
    if (kind === 'logs') expect(yield* read.text).toBe('corrected')
    else expect(read.status).toBe(405)
    expect((yield* client.del(path)).status).toBe(204)
    expect((yield* client.del(path)).status).toBe(204)
    expect((yield* client.head(path)).status).toBe(404)
  }
})

const workout = Effect.gen(function* () {
  const client = yield* phone
  const path = '/v1/workout'
  yield* client.del(path)
  expect((yield* client.get(path)).status).toBe(204)
  const plan = HttpBody.text('{"intervals":[30,90]}', 'application/json')
  const saved = yield* client.put(path, { body: plan })
  expect(saved.status).toBe(201)
  const tag = saved.headers.etag
  expect(tag).toMatch(/^"[0-9a-f]{64}"$/)
  const pulled = yield* client.get(path)
  expect(pulled.headers.etag).toBe(tag)
  expect(pulled.headers['content-type']).toBe('application/json')
  expect(yield* pulled.json).toEqual({ intervals: [30, 90] })
  const retry = yield* client.put(path, { body: plan })
  expect(retry.status).toBe(200)
  expect(retry.headers.etag).toBe(tag)
  const updated = yield* client.put(path, { body: HttpBody.text('changed') })
  expect(updated.headers.etag).not.toBe(tag)
  for (const headers of [
    {},
    { authorization: 'Bearer wrong' },
    { authorization: 'Bearer ' + syncToken + 'x' },
  ]) {
    expect((yield* HttpClient.get(path, { headers })).status).toBe(401)
    expect((yield* HttpClient.del(path, { headers })).status).toBe(401)
    expect((yield* HttpClient.put(path, { headers, body: plan })).status).toBe(
      401,
    )
  }
  expect(yield* (yield* client.get(path)).text).toBe('changed')
  expect((yield* client.del(path)).status).toBe(204)
  expect((yield* client.get(path)).status).toBe(204)
})

const rejected = Effect.gen(function* () {
  const client = yield* phone
  for (const path of [
    '.fit',
    'a b.fit',
    'a%2Fb.fit',
    'ride.trace',
    'ride',
    'a'.repeat(97) + '.fit',
  ]) {
    expect(
      (yield* client.put('/v1/rides/' + path, { body: HttpBody.text('x') }))
        .status,
    ).toBe(400)
  }
  const path = '/v1/rides/' + crypto.randomUUID() + '.fit'
  expect((yield* client.put(path, { body: HttpBody.text('') })).status).toBe(
    400,
  )
  const mib = 1024 * 1024
  const oversized = new Uint8Array(16 * mib + 1)
  for (const body of [
    HttpBody.uint8Array(oversized),
    HttpBody.stream(
      Stream.fromIterable([
        oversized.subarray(0, mib),
        oversized.subarray(mib),
      ]),
    ),
  ]) {
    // The Worker may close the connection with a 413 before the client finishes sending.
    const result = yield* client.put(path, { body }).pipe(Effect.result)
    if (result._tag === 'Success') expect(result.success.status).toBe(413)
    else
      expect(String(result.failure.cause)).toMatch(/reset|closed|socket|EPIPE/i)
    expect((yield* client.head(path)).status).toBe(404)
  }
  expect(
    (yield* client.put(path, { body: HttpBody.text('recovered') })).status,
  ).toBe(201)
  expect((yield* client.head(path)).status).toBe(200)
  yield* client.del(path)
})

export const syncStories = {
  'a phone resumes a ride, trace and log upload without duplicating files':
    upload,
  'a phone tracks workout changes and refuses unauthenticated replacements':
    workout,
  'invalid or oversized rides leave no partial upload and the next sync succeeds':
    rejected,
}
