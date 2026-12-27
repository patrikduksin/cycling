import * as Schema from 'effect/Schema'
import { exportJWK, generateKeyPair, SignJWT } from 'jose'
import { assert, expect, vi } from 'vitest'

export const origin = 'https://rides.example.com'
export const credentials = {
  AUTH_BASE_URL: origin,
  GOOGLE_CLIENT_ID: 'google-test',
  GOOGLE_CLIENT_SECRET: 'test-google-secret',
  APPLE_CLIENT_ID: 'apple-test',
  APPLE_CLIENT_SECRET: 'test-apple-secret',
}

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
  expect(redirect.host).toBe(
    provider === 'google' ? 'accounts.google.com' : 'appleid.apple.com',
  )
  if (provider === 'google')
    expect(redirect.searchParams.get('code_challenge_method')).toBe('S256')
  const state = redirect.searchParams.get('state')
  assert.isNotNull(state)
  expect(start.headers.get('set-cookie')).toMatch(/HttpOnly/i)
  expect(start.headers.get('set-cookie')).toMatch(/; Secure/i)
  const callback = origin + '/api/auth/callback/' + provider
  expect(redirect.searchParams.get('redirect_uri')).toBe(callback)
  const cookie = start.headers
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
  const signedIn = await handle(
    new Request(url, { headers: { cookie, accept: 'text/html' } }),
  )
  if (login) return signedIn
  expect(signedIn.headers.get('location')).toBe(
    origin + '/api/auth/get-session',
  )
  return signedIn
}

export async function signIn(
  handle: (request: Request) => Promise<Response>,
  provider: 'google' | 'apple',
) {
  const signedIn = await socialCallback(handle, provider)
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
  const { privateKey, publicKey } = await generateKeyPair('RS256')
  const key = await exportJWK(publicKey)
  vi.stubGlobal(
    'fetch',
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const req = new Request(input, init)
      const url = new URL(req.url)
      if (url.origin === origin) return handle(req)
      if (
        url.pathname === '/oauth2/v3/certs' ||
        url.pathname === '/auth/keys'
      ) {
        return Response.json({ keys: [{ ...key, kid: 'test' }] })
      }
      const provider = new URLSearchParams(await req.text()).get('code')
      assert.isNotNull(provider)
      expect(req.url).toBe(
        provider === 'google'
          ? 'https://oauth2.googleapis.com/token'
          : 'https://appleid.apple.com/auth/token',
      )
      const idToken = await new SignJWT({
        email: provider + '@example.com',
        email_verified: true,
        name: provider,
      })
        .setProtectedHeader({ alg: 'RS256', kid: 'test' })
        .setIssuer(
          provider === 'google'
            ? 'https://accounts.google.com'
            : 'https://appleid.apple.com',
        )
        .setSubject(provider)
        .setAudience(provider + '-test')
        .setIssuedAt()
        .setExpirationTime('5m')
        .sign(privateKey)
      return Response.json({
        access_token: 'mock',
        id_token: idToken,
        token_type: 'Bearer',
      })
    },
  )
}
