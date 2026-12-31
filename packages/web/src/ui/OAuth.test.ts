import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as Schema from 'effect/Schema'
import { Component } from 'effect/ui'
import { HtmlLocator, HtmlPlay, HtmlScene } from 'effect/ui/html/testing'
import { Story, TestHost } from 'effect/ui/testing'
import { afterEach, assert, vi } from 'vitest'

import { expect, it } from '@effect/vitest'

import {
  completeProvider,
  mockProviders,
} from '../../test/server/AuthFixture.ts'
import {
  authorization,
  exchangeCode,
  mockClient,
} from '../../test/server/OAuthFixture.ts'
import { handler, origin, world } from '../../test/server/World.ts'
import { ContinueLive } from './ContinueLive.ts'
import { Continue, Message, OAuth, Page } from './OAuth.ts'

const button = (name: string) => HtmlLocator.role('button', { name })
const signIn = button('Sign in with a passkey')
const create = button('Create an account with a passkey')
const google = button('Continue with Google')
const apple = button('Continue with Apple')

afterEach(() => vi.unstubAllGlobals())

const loadPage = Effect.fn(function* (target: URL, cookie = '') {
  const response = yield* Effect.promise(() =>
    fetch(target, { headers: { origin, cookie } }),
  )
  expect(response.status).toBe(200)
  return yield* Schema.decodeUnknownEffect(Page)(
    yield* Effect.promise(() => response.json()),
  )
})

const requestAccess = Effect.gen(function* () {
  const handle = yield* handler
  yield* Effect.promise(() => mockProviders(handle))
  const key = yield* Effect.promise(mockClient)
  const url = yield* Effect.promise(() => authorization('rides:read'))
  const start = yield* Effect.promise(() =>
    fetch(url, { headers: { accept: 'text/html' } }),
  )
  const location = start.headers.get('location')
  assert.isNotNull(location)
  const loginUrl = new URL(location, origin)
  expect(loginUrl.pathname).toBe('/oauth/login')
  return { handle, key, url, loginUrl }
})

it.live(
  'a rider without a passkey can retry with signup after a cancelled prompt',
  () =>
    Effect.gen(function* () {
      const { loginUrl } = yield* requestAccess
      const login = yield* loadPage(loginUrl)
      expect(login).toEqual({
        _tag: 'Login',
        host: 'chatgpt.com',
        providers: [],
      })
      const scene = yield* HtmlScene.make(OAuth, login)
      scene
        .expect(apple)
        .toBeAbsent()
        .expect(google)
        .toBeAbsent()
        .expect(signIn)
        .toBeEnabled()
        .expect(create)
        .toBeEnabled()
      const story = yield* Story.make(OAuth, login)
      story
        .send(Message.Clicked({ choice: 'passkey' }))
        .keepPending(Continue)
        .send(Message.Clicked({ choice: 'create' }))
        .expectExact(Continue.make({ choice: 'passkey' }))
        .fail(Continue, 'Failed')
      expect(story.model).toEqual({ pending: false, failed: true })
      story
        .send(Message.Clicked({ choice: 'create' }))
        .expectExact(Continue.make({ choice: 'create' }))
      expect(story.model.failed).toBe(false)
      story.resolve(Continue, undefined)
    }).pipe(Effect.scoped, Effect.provide(world({ AUTH_BASE_URL: origin }))),
)

it.live(
  'with only Apple enabled, a failed sign-in lets the rider switch to a passkey',
  () =>
    Effect.gen(function* () {
      const { loginUrl } = yield* requestAccess
      const login = yield* loadPage(loginUrl)
      expect(login).toEqual({
        _tag: 'Login',
        host: 'chatgpt.com',
        providers: ['apple'],
      })
      const scene = yield* HtmlScene.make(OAuth, login)
      scene
        .expect(google)
        .toBeAbsent()
        .expect(signIn)
        .toBeEnabled()
        .expect(create)
        .toBeEnabled()
        .click(apple)
        .expectExact(Continue.make({ choice: 'apple' }))
        .expect(signIn)
        .toBeDisabled()
        .fail(Continue, 'Failed')
        .expect(HtmlLocator.role('alert'))
        .toHaveCount(1)
        .click(signIn)
        .expectExact(Continue.make({ choice: 'passkey' }))
        .expect(HtmlLocator.role('alert'))
        .toBeAbsent()
        .resolve(Continue, undefined)
    }).pipe(
      Effect.scoped,
      Effect.provide(
        world({
          AUTH_BASE_URL: origin,
          APPLE_CLIENT_ID: 'apple-test',
          APPLE_CLIENT_SECRET: 'test-apple-secret',
        }),
      ),
    ),
)

for (const provider of ['google', 'apple'] as const) {
  const allow = provider === 'google'
  it.live(
    `${provider} connects through the signed request and ${allow ? 'allows' : 'denies'} access`,
    () =>
      Effect.gen(function* () {
        const { handle, key, url, loginUrl } = yield* requestAccess
        const playPage = Effect.fn(function* (
          target: URL,
          buttonName: string,
          cookie = '',
        ) {
          const props = yield* loadPage(target, cookie)
          const assign = vi.fn<(url: string) => void>()
          vi.stubGlobal('location', {
            origin,
            href: target.href,
            search: target.search,
            pathname: target.pathname,
            assign,
          })
          vi.stubGlobal('window', { location: globalThis.location })
          const calls: Response[] = []
          const network = globalThis.fetch
          vi.stubGlobal(
            'fetch',
            async (input: RequestInfo | URL, init?: RequestInit) => {
              const web = new Request(input, init)
              if (new URL(web.url).origin !== origin)
                return network(input, init)
              web.headers.set('cookie', cookie)
              web.headers.set('origin', origin)
              expect(web.url).toBe(
                origin +
                  '/api/auth/' +
                  (cookie ? 'oauth2/consent' : 'sign-in/social'),
              )
              expect(web.method).toBe('POST')
              expect(await web.clone().json()).toEqual({
                ...(cookie
                  ? { accept: allow }
                  : { provider, callbackURL: target.href }),
                oauth_query: target.search.slice(1),
              })
              const response = await handle(web)
              calls.push(response)
              return response
            },
          )
          const play = yield* HtmlPlay.make(
            OAuth.pipe(Component.provide(ContinueLive)),
            props,
          )
          if (cookie) {
            yield* play
              .expect(HtmlLocator.role('listitem'))
              .toHaveText('Read your rider profile and ride summaries')
            yield* play.expect(signIn).toBeAbsent()
          } else {
            yield* play.expect(google).toBeEnabled()
            yield* play.expect(apple).toBeEnabled()
          }
          yield* play.click(button(buttonName))
          yield* play
            .expect(cookie ? button(allow ? 'Cancel' : 'Allow access') : signIn)
            .toBeDisabled()
          // Better Auth uses native WebCrypto promises outside the UI scheduler.
          const host = yield* TestHost.TestHost
          yield* TestHost.settle.pipe(
            Effect.repeat({ while: () => host.pending().length > 0 }),
            Effect.timeout('3 seconds'),
          )
          vi.stubGlobal('fetch', network)
          vi.stubGlobal('window', undefined)
          const [call] = calls
          assert.isDefined(call)
          expect(calls).toHaveLength(1)
          const [redirect] = assign.mock.calls[0] ?? []
          assert.isDefined(redirect)
          return { redirect: new URL(redirect), headers: call.headers }
        })
        const login = yield* playPage(
          loginUrl,
          provider === 'google'
            ? 'Continue with Google'
            : 'Continue with Apple',
        )
        const session = yield* Effect.promise(() =>
          completeProvider(handle, provider, login.redirect, login.headers),
        )
        const next = session.headers.get('location')
        assert.isNotNull(next)
        const cookie = session.headers
          .getSetCookie()
          .map(value => value.split(';')[0])
          .join('; ')
        const { redirect } = yield* playPage(
          new URL(next, origin),
          allow ? 'Allow access' : 'Cancel',
          cookie,
        )
        if (allow) {
          const grant = yield* Effect.promise(() =>
            exchangeCode(key, url, redirect.href),
          )
          expect(grant.access_token).toBeTruthy()
        } else {
          expect(redirect.searchParams.get('error')).toBe('access_denied')
          expect(redirect.searchParams.has('code')).toBe(false)
        }
      }).pipe(
        Effect.scoped,
        Effect.provide(Layer.mergeAll(TestHost.layer(), world())),
      ),
  )
}
