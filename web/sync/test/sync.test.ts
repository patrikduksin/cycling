import { describe, expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'
import * as Schema from 'effect/Schema'
import * as HttpServerRequest from 'effect/http/HttpServerRequest'
import * as HttpServerResponse from 'effect/http/HttpServerResponse'

import { handle, parseRoute } from '../src/handle.ts'
import { memoryStore } from './memory.ts'

const remote = process.env['SYNC_URL']
const TOKEN =
  process.env['SYNC_TOKEN'] ?? 'test-token-of-at-least-32-characters'

const inProcess = (): ((request: Request) => Promise<Response>) => {
  const store = memoryStore()
  return request =>
    Effect.runPromise(
      handle(store, Option.some(TOKEN), HttpServerRequest.fromWeb(request)),
    ).then(response =>
      HttpServerResponse.toWeb(response, {
        withoutBody: request.method === 'HEAD',
      }),
    )
}

const send = remote === undefined ? inProcess() : fetch
const base = remote ?? 'http://sync.test'
const run = crypto.randomUUID().slice(0, 8)

const call = (
  method: string,
  path: string,
  options: {
    body?: Uint8Array | string
    token?: string | null
    type?: string
  } = {},
): Promise<Response> => {
  const headers = new Headers()
  const token = options.token === undefined ? TOKEN : options.token
  if (token !== null) headers.set('authorization', `Bearer ${token}`)
  if (options.type !== undefined) headers.set('content-type', options.type)
  return send(
    new Request(`${base}${path}`, {
      method,
      headers,
      ...(options.body === undefined ? {} : { body: options.body }),
    }),
  )
}

const Stored = Schema.Struct({
  name: Schema.String,
  size: Schema.Finite,
  sha256: Schema.String,
})
const Listing = Schema.Record(
  Schema.String,
  Schema.Array(
    Schema.Struct({
      name: Schema.String,
      size: Schema.Finite,
      uploaded: Schema.String,
    }),
  ),
)

const bytes = (length: number, seed: number): Uint8Array<ArrayBuffer> =>
  Uint8Array.from({ length }, (_, index) => (index * 31 + seed) & 0xff)

describe('auth', () => {
  for (const [method, path] of [
    ['GET', '/v1/rides'],
    ['PUT', '/v1/rides/a.fit'],
    ['HEAD', '/v1/traces/a.trace'],
    ['GET', '/v1/workout'],
    ['DELETE', '/v1/workout'],
    ['GET', '/nowhere'],
  ] as const) {
    test(`${method} ${path} without the token is 401`, async () => {
      expect((await call(method, path, { token: null })).status).toBe(401)
      expect((await call(method, path, { token: 'wrong' })).status).toBe(401)
      expect((await call(method, path, { token: `${TOKEN}x` })).status).toBe(
        401,
      )
    })
  }
})

describe('names', () => {
  test('route parsing', () => {
    expect(parseRoute('/v1/rides/2026-11-29_07.12.fit')).toEqual({
      _tag: 'File',
      kind: 'rides',
      name: '2026-11-29_07.12',
    })
    expect(parseRoute('/v1/traces/t.trace')).toEqual({
      _tag: 'File',
      kind: 'traces',
      name: 't',
    })
    expect(parseRoute('/v1/rides')).toEqual({ _tag: 'Files', kind: 'rides' })
    expect(parseRoute('/v1/workout')).toEqual({ _tag: 'Workout' })
    expect(parseRoute('/v2/rides')).toEqual({ _tag: 'Unknown' })
  })

  for (const path of [
    '/v1/rides/.fit',
    '/v1/rides/a b.fit',
    '/v1/rides/a%2Fb.fit',
    '/v1/rides/ride.trace',
    '/v1/rides/ride',
    `/v1/rides/${'a'.repeat(97)}.fit`,
    '/v1/traces/ride.fit',
    '/v1/traces/ä.trace',
  ]) {
    test(`${path} is 400`, async () => {
      expect((await call('PUT', path, { body: 'x' })).status).toBe(400)
    })
  }

  test('a 96-character name is accepted', async () => {
    const name = `${run}${'n'.repeat(96 - run.length)}`
    expect(
      (await call('PUT', `/v1/rides/${name}.fit`, { body: 'x' })).status,
    ).toBe(201)
    expect((await call('DELETE', `/v1/rides/${name}.fit`)).status).toBe(204)
  })
})

describe('logs', () => {
  test('GET reads back the log a phone put', async () => {
    const path = `/v1/logs/${run}-phone.jsonl`
    const line = '{"t":1,"what":"pass end: complete; acked 3"}\n'
    expect((await call('GET', path)).status).toBe(404)
    expect((await call('PUT', path, { body: line })).status).toBe(201)
    const read = await call('GET', path)
    expect(read.status).toBe(200)
    expect(await read.text()).toBe(line)
    expect((await call('GET', `/v1/rides/${run}-x.fit`)).status).toBe(405)
    expect((await call('DELETE', path)).status).toBe(204)
  })
})

for (const [kind, extension] of [
  ['rides', '.fit'],
  ['traces', '.trace'],
  ['logs', '.jsonl'],
] as const) {
  describe(kind, () => {
    const path = `/v1/${kind}/${run}-a${extension}`

    test('PUT is idempotent, HEAD and GET list see it, DELETE removes it', async () => {
      const first = bytes(70_000, 1)
      expect((await call('HEAD', path)).status).toBe(404)

      const created = await call('PUT', path, { body: first })
      expect(created.status).toBe(201)
      const body = Schema.decodeUnknownSync(Stored)(await created.json())
      expect(body).toMatchObject({ name: `${run}-a`, size: first.length })

      expect((await call('PUT', path, { body: first })).status).toBe(200)

      const head = await call('HEAD', path)
      expect(head.status).toBe(200)
      expect(head.headers.get('etag')).toBe(`"${body.sha256}"`)

      const listed = Schema.decodeUnknownSync(Listing)(
        await (await call('GET', `/v1/${kind}`)).json(),
      )
      const entry = listed[kind]?.find(item => item.name === `${run}-a`)
      expect(entry?.size).toBe(first.length)
      expect(Number.isNaN(Date.parse(entry?.uploaded ?? ''))).toBe(false)

      const changed = await call('PUT', path, { body: bytes(70_000, 2) })
      expect(changed.status).toBe(201)

      expect((await call('DELETE', path)).status).toBe(204)
      expect((await call('HEAD', path)).status).toBe(404)
      expect((await call('DELETE', path)).status).toBe(204)
    })

    test('an empty body is 400', async () => {
      expect((await call('PUT', path, { body: new Uint8Array() })).status).toBe(
        400,
      )
    })

    test('other methods are 405', async () => {
      expect((await call('POST', path, { body: 'x' })).status).toBe(405)
      expect((await call('DELETE', `/v1/${kind}`)).status).toBe(405)
    })
  })
}

test('a ride over 16 MiB is 413', async () => {
  // Over the network the 413 goes out before the body is read, so the
  // client may see the connection reset while it still sends.
  const status = await call('PUT', `/v1/rides/${run}-big.fit`, {
    body: new Uint8Array(16 * 1024 * 1024 + 1),
  }).then(
    response => response.status,
    () => 'reset',
  )
  expect(remote === undefined ? [413] : [413, 'reset']).toContain(status)
  expect((await call('HEAD', `/v1/rides/${run}-big.fit`)).status).toBe(404)
})

test('a streamed ride over 16 MiB is 413 without Content-Length', async () => {
  const chunk = new Uint8Array(1024 * 1024)
  let sent = 0
  const body = new ReadableStream<Uint8Array>({
    pull: controller => {
      if (sent++ > 16) controller.close()
      else controller.enqueue(chunk)
    },
  })
  const status = await send(
    new Request(`${base}/v1/rides/${run}-streamed.fit`, {
      method: 'PUT',
      headers: { authorization: `Bearer ${TOKEN}` },
      body,
    }),
  ).then(
    response => response.status,
    () => 'reset',
  )
  expect(remote === undefined ? [413] : [413, 'reset']).toContain(status)
  expect((await call('HEAD', `/v1/rides/${run}-streamed.fit`)).status).toBe(404)
})

test('a 30 MB trace is stored', async () => {
  const path = `/v1/traces/${run}-big.trace`
  const trace = bytes(30_000_000, 7)
  expect((await call('PUT', path, { body: trace })).status).toBe(201)
  expect((await call('PUT', path, { body: trace })).status).toBe(200)
  expect((await call('DELETE', path)).status).toBe(204)
})

describe('workout', () => {
  test('ETag round trip, idempotent PUT, DELETE clears', async () => {
    expect((await call('DELETE', '/v1/workout')).status).toBe(204)
    expect((await call('GET', '/v1/workout')).status).toBe(204)

    const planned = bytes(300, 3)
    const put = await call('PUT', '/v1/workout', {
      body: planned,
      type: 'application/json',
    })
    expect(put.status).toBe(201)
    const tag = put.headers.get('etag')
    expect(tag).toMatch(/^"[0-9a-f]{64}"$/)

    const got = await call('GET', '/v1/workout')
    expect(got.status).toBe(200)
    expect(got.headers.get('etag')).toBe(tag)
    expect(got.headers.get('content-type')).toBe('application/json')
    expect(new Uint8Array(await got.arrayBuffer())).toEqual(planned)

    const again = await call('PUT', '/v1/workout', {
      body: planned,
      type: 'application/json',
    })
    expect(again.status).toBe(200)
    expect(again.headers.get('etag')).toBe(tag)

    const other = await call('PUT', '/v1/workout', { body: bytes(300, 4) })
    expect(other.status).toBe(201)
    expect(other.headers.get('etag')).not.toBe(tag)
    expect((await call('GET', '/v1/workout')).headers.get('etag')).toBe(
      other.headers.get('etag'),
    )

    expect((await call('DELETE', '/v1/workout')).status).toBe(204)
    expect((await call('GET', '/v1/workout')).status).toBe(204)
  })

  test('other methods are 405', async () => {
    expect((await call('POST', '/v1/workout', { body: 'x' })).status).toBe(405)
  })
})
