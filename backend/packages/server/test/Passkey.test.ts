import { RuntimeContext } from 'alchemy'
import { applySetCookies } from 'better-auth/cookies'
import * as ConfigProvider from 'effect/ConfigProvider'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Redacted from 'effect/Redacted'
import * as HttpEffect from 'effect/http/HttpEffect'
import {
  AuthenticatorEmulator,
  PasskeysCredentialsMemoryRepository,
  WebAuthnEmulator,
} from 'nid-webauthn-emulator'
import { afterEach, assert, expect, it, vi } from 'vitest'

import { Memory } from '@alchemy.run/better-auth'

import { Auth, authLayer } from '../src/Auth.ts'
import {
  credentials,
  mockProviders,
  origin,
  signIn,
  socialCallback,
} from './AuthFixture.ts'
import { mockClient, authorization } from './OAuthFixture.ts'
const config = ConfigProvider.fromUnknown(credentials)

function authenticator(verified = true) {
  return new WebAuthnEmulator(
    new AuthenticatorEmulator({
      credentialsRepository: new PasskeysCredentialsMemoryRepository(),
      userMakeCredentialInteraction: () => ({
        options: { up: true, uv: verified },
      }),
    }),
  )
}

async function browser() {
  const session: { createdAt: Date }[] = []
  const db = { user: [], passkey: [], session }
  const layer = authLayer(Redacted.make(crypto.randomUUID())).pipe(
    Layer.provide(Memory(db)),
    Layer.provide(ConfigProvider.layer(config)),
  )
  const auth = await Effect.runPromise(Auth.pipe(Effect.provide(layer)))
  const handle = HttpEffect.toWebHandler(
    auth.fetch.pipe(Effect.provide(RuntimeContext.phantom)),
  )
  const headers = new Headers({ origin, 'content-type': 'application/json' })
  async function request<T = unknown>(
    path: string,
    body?: object,
    status = 200,
  ) {
    const response = await handle(
      new Request(origin + '/api/auth/' + path, {
        headers,
        ...(body && { method: 'POST', body: JSON.stringify(body) }),
      }),
    )
    expect(response.status, path).toBe(status)
    applySetCookies(headers, response.headers.getSetCookie())
    return response.json<T>()
  }
  async function register(
    key: WebAuthnEmulator,
    {
      signUp = false,
      createSession,
    }: { signUp?: boolean; createSession?: boolean } = {},
    status = 200,
  ) {
    const options = await request<Parameters<typeof key.createJSON>[1]>(
      'passkey/generate-register-options' + (signUp ? '?context=sign-up' : ''),
    )
    expect(options).toMatchObject({
      rp: { id: 'rides.example.com' },
      authenticatorSelection: {
        residentKey: 'required',
        userVerification: 'required',
      },
    })
    const response = key.createJSON(origin, options)
    return request(
      'passkey/verify-registration',
      { response, createSession: createSession ?? signUp },
      status,
    )
  }
  return { db, request, register, handle, headers }
}

it('signs up without an email and returns to the same rider with either passkey', async () => {
  const { db, request, register } = await browser()
  const first = authenticator()
  await register(first, { signUp: true })
  const { user } = await request<{ user: { id: string } }>('get-session')
  expect(user).toMatchObject({ id: expect.any(String), emailVerified: false })

  const second = authenticator()
  await register(second)
  expect(db.user).toHaveLength(1)
  expect(db.passkey).toHaveLength(2)

  for (const key of [first, second]) {
    await request('sign-out', {})
    expect(await request('get-session')).toBeNull()
    const options = await request<Parameters<typeof key.getJSON>[1]>(
      'passkey/generate-authenticate-options',
    )
    expect(options).toMatchObject({ userVerification: 'required' })
    const response = key.getJSON(origin, options)
    await request('passkey/verify-authentication', { response })
    expect(await request('get-session')).toMatchObject({
      user: { id: user.id },
    })
  }
})

it('creates no rider or passkey when user verification fails', async () => {
  const { db, register } = await browser()
  const key = authenticator(false)
  expect(await register(key, { signUp: true }, 400)).toMatchObject({
    code: 'FAILED_TO_VERIFY_REGISTRATION',
  })
  expect(db.user).toHaveLength(0)
  expect(db.passkey).toHaveLength(0)
})

it('rejects stale or revoked enrollment before prompting for a passkey', async () => {
  const { db, headers, register, request } = await browser()
  await register(authenticator(), { signUp: true })
  const path = 'passkey/generate-register-options'
  await request(path + '?context=sign-up', undefined, 409)
  headers.set('authorization', 'Bearer another-session')
  await request('link-social', { provider: 'google' }, 400)
  headers.delete('authorization')
  for (const session of db.session) {
    session.createdAt = new Date(Date.now() - 2 * 24 * 60 * 60 * 1000)
  }
  expect(await request(path, undefined, 403)).toMatchObject({
    code: 'SESSION_NOT_FRESH',
  })
  await request('link-social', { provider: 'google' }, 403)
  db.session.length = 0
  await request(path, undefined, 401)
  expect(db.user).toHaveLength(1)
  expect(db.passkey).toHaveLength(1)
})

it('cleans up a new rider when a non-transactional credential insert fails', async () => {
  const { db, register } = await browser()
  const keys = Object.freeze(db.passkey)
  Object.defineProperty(db, 'passkey', {
    get: () => keys,
    set: rows => {
      expect(rows).toHaveLength(0)
    },
  })
  await register(authenticator(), { signUp: true, createSession: false }, 500)
  expect(db.user).toHaveLength(0)
  expect(db.passkey).toHaveLength(0)
})

afterEach(() => vi.unstubAllGlobals())

it.each(['google', 'apple'] as const)(
  'can return to a passkey account through explicitly linked %s',
  async provider => {
    const { db, handle, headers, register, request } = await browser()
    await mockProviders(handle)
    await register(authenticator(), { signUp: true })
    const { user } = await request<{ user: { id: string } }>('get-session')
    const cookie = headers.get('cookie')
    assert.isNotNull(cookie)
    await socialCallback(handle, provider, cookie)
    await request('sign-out', {})
    const linked = await signIn(handle, provider)
    headers.set('cookie', linked.cookie)
    expect(await request('get-session')).toMatchObject({
      user: { id: user.id },
    })
    expect(db.user).toHaveLength(1)
  },
)

it('resumes a signed OAuth request after passkey signup', async () => {
  const { request, handle, headers } = await browser()
  await mockClient()
  const start = await handle(
    new Request(await authorization('rides:read'), {
      headers: { accept: 'text/html' },
    }),
  )
  const login = new URL(start.headers.get('location') ?? '', origin)
  expect(login.pathname).toBe('/oauth/login')
  const key = authenticator()
  const options = await request<Parameters<typeof key.createJSON>[1]>(
    'passkey/generate-register-options?context=sign-up',
  )
  headers.set('accept', 'application/json')
  const { url } = await request<{ url: string }>(
    'passkey/verify-registration',
    {
      response: key.createJSON(origin, options),
      createSession: true,
      oauth_query: login.search.slice(1),
    },
  )
  expect(new URL(url, origin).pathname).toBe('/oauth/consent')
})
