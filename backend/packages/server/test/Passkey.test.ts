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
import { expect, it } from 'vitest'

import { Memory } from '@alchemy.run/better-auth'

import { Auth, authLayer } from '../src/Auth.ts'

const origin = 'https://rides.example.com'
const config = ConfigProvider.fromUnknown({
  AUTH_BASE_URL: origin,
  GOOGLE_CLIENT_ID: 'google-test',
  GOOGLE_CLIENT_SECRET: 'test-google-secret',
  APPLE_CLIENT_ID: 'apple-test',
  APPLE_CLIENT_SECRET: 'test-apple-secret',
})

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
    { createSession = false } = {},
    status = 200,
  ) {
    const options = await request<Parameters<typeof key.createJSON>[1]>(
      'passkey/generate-register-options',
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
      { response, createSession },
      status,
    )
  }
  return { db, request, register }
}

it('signs up without an email and returns to the same rider with either passkey', async () => {
  const { db, request, register } = await browser()
  const first = authenticator()
  await register(first, { createSession: true })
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
  expect(await register(key, { createSession: true }, 400)).toMatchObject({
    code: 'FAILED_TO_VERIFY_REGISTRATION',
  })
  expect(db.user).toHaveLength(0)
  expect(db.passkey).toHaveLength(0)
})

it('requires a recent sign-in to add a passkey to an existing account', async () => {
  const { db, register } = await browser()
  await register(authenticator(), { createSession: true })
  for (const session of db.session) {
    session.createdAt = new Date(Date.now() - 2 * 24 * 60 * 60 * 1000)
  }
  expect(await register(authenticator(), {}, 403)).toMatchObject({
    code: 'SESSION_NOT_FRESH',
  })
  expect(db.user).toHaveLength(1)
  expect(db.passkey).toHaveLength(1)
})
