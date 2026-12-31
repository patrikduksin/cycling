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

const login = {
  _tag: 'Login',
  host: 'chatgpt.com',
  providers: ['google', 'apple'],
} as const
const consent = {
  _tag: 'Consent',
  name: 'Rider',
  host: login.host,
  permissions: ['Read your rider profile and ride summaries'],
} as const
const button = (name: string) => HtmlLocator.role('button', { name })

afterEach(() => vi.unstubAllGlobals())

it.effect('submits once until the browser action fails or redirects', () =>
  Effect.gen(function* () {
    const story = yield* Story.make(OAuth, login)
    story
      .send(Message.Clicked({ choice: 'passkey' }))
      .keepPending(Continue)
      .send(Message.Clicked({ choice: 'create' }))
      .expectExact(Continue)
    expect(story.pending[0]?.command.args).toEqual({ choice: 'passkey' })
    story.fail(Continue, 'Failed')
    expect(story.model).toEqual({ pending: false, failed: true })
    story.send(Message.Clicked({ choice: 'create' })).expectExact(Continue)
    expect(story.pending[0]?.command.args).toEqual({ choice: 'create' })
    expect(story.model.failed).toBe(false)
    story.resolve(Continue, undefined)
  }),
)

it.effect('offers all sign-in methods and lets the rider retry', () =>
  Effect.gen(function* () {
    const scene = yield* HtmlScene.make(OAuth, login)
    scene
      .expect(button('Sign in with a passkey'))
      .toBeEnabled()
      .expect(button('Create an account with a passkey'))
      .toBeEnabled()
      .click(button('Continue with Apple'))
      .expect(button('Continue with Google'))
      .toBeDisabled()
      .fail(Continue, 'Failed')
      .expect(HtmlLocator.role('alert'))
      .toHaveCount(1)
      .click(button('Continue with Google'))
      .expect(HtmlLocator.role('alert'))
      .toBeAbsent()
    expect(scene.pending[0]?.command.args).toEqual({ choice: 'google' })
    scene.resolve(Continue, undefined)
  }),
)

it.effect('shows only passkeys when social sign-in is unavailable', () =>
  Effect.gen(function* () {
    const scene = yield* HtmlScene.make(OAuth, { ...login, providers: [] })
    scene
      .expect(button('Sign in with a passkey'))
      .toBeEnabled()
      .expect(button('Create an account with a passkey'))
      .toBeEnabled()
      .expect(button('Continue with Google'))
      .toBeAbsent()
      .expect(button('Continue with Apple'))
      .toBeAbsent()
  }),
)

it.effect('shows the signed permissions and allows cancellation', () =>
  Effect.gen(function* () {
    const scene = yield* HtmlScene.make(OAuth, consent)
    scene
      .expect(HtmlLocator.role('listitem'))
      .toHaveText(consent.permissions[0])
      .expect(button('Sign in with a passkey'))
      .toBeAbsent()
      .click(button('Cancel'))
      .expect(button('Allow access'))
      .toBeDisabled()
    expect(scene.pending[0]?.command.args).toEqual({ choice: 'deny' })
    scene.resolve(Continue, undefined)
  }),
)

for (const provider of ['google', 'apple'] as const) {
  const allow = provider === 'google'
  it.live(
    `${provider} connects through the signed request and ${allow ? 'allows' : 'denies'} access`,
    () =>
      Effect.gen(function* () {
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
        const playPage = Effect.fn(function* (
          target: URL,
          buttonName: string,
          cookie = '',
        ) {
          const headers = { origin, cookie }
          const data = yield* Effect.promise(() =>
            handle(new Request(target, { headers })).then(r => r.json()),
          )
          const props = yield* Schema.decodeUnknownEffect(Page)(data)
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
          yield* play.click(button(buttonName))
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
