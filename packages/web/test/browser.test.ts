import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import { McpClient, McpProtocol } from 'effect/ai'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import { chromium, type Page } from 'playwright-core'

import website from '../src/ui/worker.ts'
import { providers } from './server/Providers.ts'
import { credentials, handler, publicClient, world } from './server/World.ts'

const redirect = 'https://client.example.com/callback'
const client = {
  client_id: publicClient,
  client_name: 'Local test client',
  redirect_uris: [redirect],
  token_endpoint_auth_method: 'none',
  grant_types: ['authorization_code', 'refresh_token'],
}

async function authorization(origin: string, resource: string) {
  const verifier = crypto.randomUUID() + crypto.randomUUID()
  const digest = await crypto.subtle.digest(
    'SHA-256',
    new TextEncoder().encode(verifier),
  )
  const state = crypto.randomUUID()
  const url =
    origin +
    '/api/auth/oauth2/authorize?' +
    new URLSearchParams({
      client_id: publicClient,
      redirect_uri: redirect,
      resource,
      response_type: 'code',
      scope: 'rides:read offline_access',
      state,
      code_challenge_method: 'S256',
      code_challenge: Buffer.from(digest).toString('base64url'),
    })
  return { url, verifier, state }
}
async function authorize(page: Page, origin: string, resource: string) {
  for (const provider of ['google', 'apple']) {
    const host =
      provider === 'google' ? 'accounts.google.com' : 'appleid.apple.com'
    await page.route('https://' + host + '/**', async route => {
      const params = new URL(route.request().url()).searchParams
      const callback = params.get('redirect_uri')
      expect(callback).toBe(origin + '/api/auth/callback/' + provider)
      const state = params.get('state')
      expect(state).toMatch(/^[a-zA-Z0-9._~-]+$/)
      await route.fulfill({
        contentType: 'text/html',
        body: `<form action="${callback}" method="${provider === 'apple' ? 'POST' : 'GET'}"><input name="state" value="${state}"><input name="code" value="${provider}"></form><script>document.forms[0].submit()</script>`,
      })
    })
    await page.goto((await authorization(origin, resource)).url)
    await page
      .getByRole('button', {
        name:
          provider === 'google'
            ? 'Continue with Google'
            : 'Continue with Apple',
      })
      .click()
    await page.getByRole('button', { name: 'Cancel' }).click()
    await page.waitForURL(redirect + '**')
    await page.context().clearCookies()
  }
  const stylesheet = page.waitForResponse(
    response => response.request().resourceType() === 'stylesheet',
  )
  const click = (name: string) =>
    page.getByRole('button', { name, exact: true }).click()
  await page.goto((await authorization(origin, resource)).url)
  expect((await stylesheet).ok()).toBe(true)
  await click('Create an account with a passkey')
  await click('Cancel')
  await page.waitForURL(redirect + '**')
  const denied = new URL(page.url()).searchParams
  expect(denied.get('error')).toBe('access_denied')
  expect(denied.has('code')).toBe(false)
  await page.context().clearCookies()
  const { url, verifier, state } = await authorization(origin, resource)
  await page.goto(url)
  await click('Sign in with a passkey')
  await click('Allow access')
  await page.waitForURL(redirect + '**')
  const callback = new URL(page.url()).searchParams
  expect(callback.get('state')).toBe(state)
  expect(callback.get('iss')).toBe(origin)
  const grant = await fetch(origin + '/api/auth/oauth2/token', {
    method: 'POST',
    body: new URLSearchParams({
      client_id: publicClient,
      resource,
      redirect_uri: redirect,
      code_verifier: verifier,
      grant_type: 'authorization_code',
      code: callback.get('code') ?? '',
    }),
  })
  expect(grant.status).toBe(200)
  return grant.json()
}

const flow = Effect.gen(function* () {
  const executablePath = Bun.which('chromium') ?? Bun.which('google-chrome')
  if (!executablePath) return yield* Effect.die('Chromium is required')
  const browser = yield* Effect.acquireRelease(
    Effect.promise(() => chromium.launch({ executablePath })),
    browser => Effect.promise(() => browser.close()),
  )
  const page = yield* Effect.promise(() => browser.newPage())
  page.setDefaultTimeout(6000)

  const cdp = yield* Effect.promise(() => page.context().newCDPSession(page))
  yield* Effect.promise(() => cdp.send('WebAuthn.enable'))
  const { authenticatorId } = yield* Effect.promise(() =>
    cdp.send('WebAuthn.addVirtualAuthenticator', {
      options: {
        protocol: 'ctap2',
        transport: 'internal',
        hasResidentKey: true,
        hasUserVerification: true,
        isUserVerified: true,
        automaticPresenceSimulation: true,
      },
    }),
  )

  const external = yield* Effect.promise(providers)
  const network = globalThis.fetch
  yield* Effect.acquireRelease(
    Effect.sync(() => {
      globalThis.fetch = Object.assign(
        (input: Request | string | URL, init?: RequestInit) => {
          const url = new URL(
            input instanceof Request ? input.url : String(input),
          )
          if (url.href === publicClient)
            return Promise.resolve(Response.json(client))
          if (url.hostname === 'localhost') return network(input, init)
          return external(
            input instanceof Request
              ? new Request(input, init)
              : new Request(url.href, init),
          )
        },
        network,
      )
    }),
    () =>
      Effect.sync(() => {
        globalThis.fetch = network
      }),
  )
  yield* Effect.promise(() =>
    page.route(redirect + '**', route => route.fulfill({ body: 'Complete' })),
  )

  const server = yield* Effect.acquireRelease(
    Effect.sync(() =>
      Bun.serve({
        hostname: '127.0.0.1',
        port: 0,
        fetch: () => new Response(null, { status: 503 }),
      }),
    ),
    server => Effect.promise(() => server.stop(true)),
  )
  const origin = 'http://localhost:' + server.port
  const handle = yield* handler.pipe(
    Effect.provide(
      yield* Layer.build(world({ ...credentials, AUTH_BASE_URL: origin })),
    ),
  )
  const traces: string[] = []
  const parents: string[] = []
  server.reload({
    fetch: async request => {
      const path = new URL(request.url).pathname
      if (path === '/api/telemetry/v1/traces')
        traces.push(await request.clone().text())
      if (path === '/api/auth/oauth2/consent') {
        const id = request.headers.get('traceparent')?.split('-')[1]
        if (id) parents.push(id)
      }
      return website.fetch(request, {
        CYCLING: { fetch: handle },
        ASSETS: {
          async fetch(req) {
            const path = new URL(req.url).pathname
            if (path !== '/' && !/^\/assets\/[\w.-]+$/.test(path))
              return new Response(null, { status: 404 })
            const file = Bun.file(
              new URL(
                '../dist' + (path === '/' ? '/index.html' : path),
                import.meta.url,
              ),
            )
            return new Response(file, {
              headers: { 'content-type': file.type },
            })
          },
        },
      })
    },
  })
  yield* Effect.promise(async () => {
    await page.goto(origin)
    await page.getByRole('heading', { name: 'Connect to Cycling' }).waitFor()
    expect(await page.getByRole('button').count()).toBe(0)
    expect(await page.locator('code').textContent()).toBe(origin + '/mcp')
    expect(
      await page
        .getByRole('link', { name: 'Share a USB device' })
        .getAttribute('href'),
    ).toBe('/connect')
  })
  const resource = origin + '/mcp'
  const token = yield* Effect.promise(() => authorize(page, origin, resource))
  const grant = yield* Schema.decodeUnknownEffect(
    Schema.Struct({
      access_token: Schema.NonEmptyString,
      refresh_token: Schema.NonEmptyString,
    }),
  )(token)
  const me = yield* Effect.gen(function* () {
    const mcp = yield* McpClient.McpClient
    const tool = (yield* mcp.listTools()).find(
      t => t.name === 'RiderApi_GetMe_ask',
    )
    if (!tool) return yield* Effect.die('Missing profile tool')
    return yield* mcp.callTool({ tool, arguments: { input: {} } })
  }).pipe(
    Effect.provide(
      McpClient.layerHttp({
        name: 'browser-test',
        version: '1',
        protocol: McpProtocol.v2026_07_28,
        url: resource,
        headers: { authorization: 'Bearer ' + grant.access_token },
      }).pipe(Layer.provide(FetchHttpClient.layer)),
    ),
  )
  yield* Effect.promise(async () => {
    // Leave just one discoverable credential for the automated sign-in.
    await cdp.send('WebAuthn.clearCredentials', { authenticatorId })
    await cdp.send('Page.enable')
    for (const choice of [
      'Create an account with a passkey',
      'Continue with Google',
      'Continue with Apple',
      'Sign in with a passkey',
    ]) {
      await page.context().clearCookies()
      const { url, verifier, state } = await authorization(origin, resource)
      const challenge = new URL(url).searchParams.get('code_challenge')
      await page.goto(
        origin + '/oauth/phone?state=' + state + '&code_challenge=' + challenge,
      )
      await page.getByRole('button', { name: choice }).click()
      await page.getByRole('button', { name: 'Continue to VANA' }).waitFor()
      if (choice !== 'Sign in with a passkey') continue
      const callbackUrl = new Promise<URL>(resolve => {
        cdp.once('Page.frameRequestedNavigation', ({ url }) =>
          resolve(new URL(url)),
        )
      })
      const complete = page.waitForResponse(origin + '/api/auth/phone/approve')
      await page.getByRole('button', { name: 'Continue to VANA' }).click()
      expect((await complete).status()).toBe(200)
      const callback = await callbackUrl
      expect(callback.protocol).toBe('computer.cycling.vana:')
      expect(callback.pathname).toBe('/signin')
      expect(callback.searchParams.get('state')).toBe(state)
      expect(callback.searchParams.size).toBe(2)
      const code = callback.searchParams.get('code')
      const exchange = (proof: string) =>
        fetch(origin + '/api/auth/phone/exchange', {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ code, code_verifier: proof }),
        })
      expect(
        (await exchange(verifier.split('').reverse().join(''))).status,
      ).toBe(401)
      const response = await exchange(verifier)
      expect(response.status).toBe(200)
      expect(response.headers.has('set-auth-token')).toBe(true)
      expect((await exchange(verifier)).status).toBe(401)
    }
  })
  expect(parents).toHaveLength(4)
  expect(
    traces.some(
      trace =>
        trace.includes('cycling-web') && parents.some(id => trace.includes(id)),
    ),
  ).toBe(true)
  expect(
    traces.some(trace =>
      /oauth_query|client_secret|session_token|code_challenge|access_token|@example.com/.test(
        trace,
      ),
    ),
  ).toBe(false)
  expect(me.structuredContent).toEqual({
    userId: expect.any(String),
    name: expect.stringMatching(/^Rider /),
  })
})

test(
  'Chromium checks phone and MCP access with both provider callbacks and passkeys',
  () => Effect.runPromise(Effect.scoped(flow)),
  30000,
)
