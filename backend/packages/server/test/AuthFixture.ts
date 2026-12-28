import * as Schema from 'effect/Schema'
import { assert, expect, vi } from 'vitest'

import { providers } from './Providers.ts'
import { origin } from './World.ts'

export const socialCallback = async (
  handle: (request: Request) => Promise<Response>,
  provider: 'google' | 'apple',
  linkCookie?: string,
  login?: URL,
) => {
  const start = await handle(
    new Request(
      origin + '/api/auth/' + (linkCookie ? 'link-social' : 'sign-in/social'),
      {
        method: 'POST',
        headers: {
          origin,
          'content-type': 'application/json',
          ...(linkCookie ? { cookie: linkCookie } : {}),
        },
        body: JSON.stringify({
          provider,
          callbackURL: login?.href ?? origin + '/api/auth/get-session',
          oauth_query: login?.search.slice(1),
        }),
      },
    ),
  )
  expect(start.status).toBe(200)
  const redirect = Schema.decodeUnknownSync(
    Schema.Struct({ url: Schema.URLFromString }),
  )(await start.json()).url
  const signedIn = await completeProvider(
    handle,
    provider,
    redirect,
    start.headers,
  )
  if (login) return signedIn
  expect(signedIn.headers.get('location')).toBe(
    origin + '/api/auth/get-session',
  )
  return signedIn
}

export async function completeProvider(
  handle: (request: Request) => Promise<Response>,
  provider: 'google' | 'apple',
  redirect: URL,
  headers: Headers,
) {
  expect(redirect.host).toBe(
    provider === 'google' ? 'accounts.google.com' : 'appleid.apple.com',
  )
  if (provider === 'google')
    expect(redirect.searchParams.get('code_challenge_method')).toBe('S256')
  const state = redirect.searchParams.get('state')
  assert.isNotNull(state)
  expect(headers.get('set-cookie')).toMatch(/HttpOnly/i)
  expect(headers.get('set-cookie')).toMatch(/; Secure/i)
  expect(headers.get('set-cookie')).toMatch(/SameSite=Lax/i)
  const callback = origin + '/api/auth/callback/' + provider
  expect(redirect.searchParams.get('redirect_uri')).toBe(callback)
  const cookie = headers
    .getSetCookie()
    .map(value => value.split(';')[0])
    .join('; ')
  const params = new URLSearchParams({
    state,
    code: provider,
  })
  let url = callback + '?' + params
  if (provider === 'apple') {
    expect(redirect.searchParams.get('response_mode')).toBe('form_post')
    const post = await handle(
      new Request(callback, {
        method: 'POST',
        headers: { origin: 'https://appleid.apple.com' },
        body: params,
      }),
    )
    expect(post.status).toBe(302)
    const location = post.headers.get('location')
    assert.isNotNull(location)
    url = location
  }
  return handle(new Request(url, { headers: { cookie, accept: 'text/html' } }))
}

export async function signIn(
  handle: (request: Request) => Promise<Response>,
  provider: 'google' | 'apple',
) {
  const signedIn = await socialCallback(handle, provider)
  const session = signedIn.headers
    .getSetCookie()
    .find(s => s.startsWith('__Secure-better-auth.session_token='))
  assert.isDefined(session)
  for (const flag of ['HttpOnly', 'Secure', 'SameSite=Strict'])
    expect(session.split('; ')).toContain(flag)
  const token = signedIn.headers.get('set-auth-token')
  assert.isNotNull(token)
  return {
    token,
    cookie: signedIn.headers
      .getSetCookie()
      .map(value => value.split(';')[0])
      .join('; '),
  }
}

export async function mockProviders(
  handle: (request: Request) => Promise<Response>,
) {
  const external = await providers()
  const network = globalThis.fetch
  vi.stubGlobal(
    'fetch',
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const req = new Request(input, init)
      const url = new URL(req.url)
      if (url.hostname === '127.0.0.1') return network(input, init)
      if (url.origin === origin) return handle(req)
      return external(req)
    },
  )
}
