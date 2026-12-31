import { exportJWK, generateKeyPair, SignJWT } from 'jose'
import { assert, expect, vi } from 'vitest'

import { origin, publicClient } from './World.ts'

const clientId = 'https://chatgpt.com/oauth/client.json'
const redirect = 'https://chatgpt.com/connector_platform_oauth_redirect'
export const resource = origin + '/mcp'
const endpoint = origin + '/api/auth/oauth2/'

export async function mockClient() {
  const { privateKey, publicKey } = await generateKeyPair('RS256')
  const jwks = 'https://chatgpt.com/oauth/jwks.json'
  const original = globalThis.fetch
  vi.stubGlobal(
    'fetch',
    async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = input instanceof Request ? input.url : String(input)
      if (url === publicClient)
        return Response.json({
          client_id: publicClient,
          client_name: 'Public client',
          redirect_uris: ['https://client.example.com/callback'],
          token_endpoint_auth_method: 'none',
          grant_types: ['authorization_code'],
        })
      if (url === clientId)
        return Response.json({
          client_id: clientId,
          client_name: 'ChatGPT',
          client_uri: 'https://chatgpt.com/',
          redirect_uris: [redirect],
          token_endpoint_auth_method: 'private_key_jwt',
          token_endpoint_auth_methods_supported: ['none', 'private_key_jwt'],
          token_endpoint_auth_signing_alg: 'RS256',
          jwks_uri: jwks,
          response_types: ['code'],
          grant_types: [
            'authorization_code',
            'refresh_token',
            'urn:ietf:params:oauth:grant-type:jwt-bearer',
          ],
        })
      if (url === jwks)
        return Response.json({
          keys: [
            {
              ...(await exportJWK(publicKey)),
              kid: 'chatgpt',
              alg: 'RS256',
              use: 'sig',
            },
          ],
        })
      return original(input, init)
    },
  )
  return privateKey
}

const verifier = crypto.randomUUID() + crypto.randomUUID()

export async function authorization(scope: string) {
  const digest = await crypto.subtle.digest(
    'SHA-256',
    new TextEncoder().encode(verifier),
  )
  const query = new URLSearchParams({
    client_id: clientId,
    redirect_uri: redirect,
    resource,
    response_type: 'code',
    scope,
    state: crypto.randomUUID(),
    code_challenge_method: 'S256',
    code_challenge: Buffer.from(digest).toString('base64url'),
  })
  return endpoint + 'authorize?' + query
}

export async function exchange(key: CryptoKey, params: Record<string, string>) {
  const assertion = await new SignJWT({})
    .setProtectedHeader({ alg: 'RS256', kid: 'chatgpt' })
    .setIssuer(clientId)
    .setSubject(clientId)
    .setAudience(endpoint + 'token')
    .setIssuedAt()
    .setExpirationTime('2m')
    .setJti(crypto.randomUUID())
    .sign(key)
  return fetch(endpoint + 'token', {
    method: 'POST',
    body: new URLSearchParams({
      client_id: clientId,
      resource,
      client_assertion_type:
        'urn:ietf:params:oauth:client-assertion-type:jwt-bearer',
      client_assertion: assertion,
      ...params,
    }),
  })
}

export async function grant(
  cookie: string,
  key: CryptoKey,
  scope = 'rides:read fits:read rides:write offline_access',
) {
  const url = await authorization(scope)
  const start = await fetch(url, { headers: { cookie, accept: 'text/html' } })
  const page = start.headers.get('location')
  assert.isNotNull(page)
  const target = new URL(page, origin)
  expect(target.pathname).toBe('/oauth/consent')
  const view = await fetch(target, { headers: { cookie } })
  expect(view.status).toBe(200)
  expect(await view.text()).toContain('chatgpt.com')
  const consent = await fetch(endpoint + 'consent', {
    method: 'POST',
    headers: { origin, cookie, 'content-type': 'application/json' },
    body: JSON.stringify({ accept: true, oauth_query: target.search.slice(1) }),
  })
  expect(consent.status).toBe(200)
  const { url: callback } = await consent.json<{ url: string }>()
  return exchangeCode(key, url, callback)
}

export async function exchangeCode(
  key: CryptoKey,
  url: string,
  callback: string,
) {
  const result = new URL(callback)
  expect(result.origin + result.pathname).toBe(redirect)
  expect(result.searchParams.get('iss')).toBe(origin)
  expect(result.searchParams.get('state')).toBe(
    new URL(url).searchParams.get('state'),
  )
  const code = result.searchParams.get('code')
  assert.isNotNull(code)
  const response = await exchange(key, {
    grant_type: 'authorization_code',
    code,
    code_verifier: verifier,
    redirect_uri: redirect,
  })
  expect(response.status).toBe(200)
  return response.json<{ access_token: string; refresh_token: string }>()
}
