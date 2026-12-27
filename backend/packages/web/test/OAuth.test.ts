import * as Effect from 'effect/Effect'
import * as Layer from 'effect/Layer'
import * as FetchHttpClient from 'effect/http/FetchHttpClient'
import { Component } from 'effect/ui'
import { HtmlLocator, HtmlPlay, HtmlScene } from 'effect/ui/html/testing'
import { Story, TestHost } from 'effect/ui/testing'
import { afterEach, assert, vi } from 'vitest'

import { expect, it } from '@effect/vitest'

import { ContinueLive } from '../src/ContinueLive.ts'
import { Continue, Message, OAuth } from '../src/OAuth.ts'

const login = { _tag: 'Login', host: 'chatgpt.com' } as const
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

const origin = 'https://rides.example.com'
const query = 'signed=abc%2Bdef'
for (const flow of [
  ...(['google', 'apple'] as const).map(provider => ({
    page: login,
    path: '/oauth/login',
    label:
      provider === 'google' ? 'Continue with Google' : 'Continue with Apple',
    endpoint: '/api/auth/sign-in/social',
    body: { provider, callbackURL: origin + '/oauth/login?' + query },
  })),
  {
    page: consent,
    path: '/oauth/consent',
    label: 'Allow access',
    endpoint: '/api/auth/oauth2/consent',
    body: { accept: true },
  },
  {
    page: consent,
    path: '/oauth/consent',
    label: 'Cancel',
    endpoint: '/api/auth/oauth2/consent',
    body: { accept: false },
  },
]) {
  it.live(
    `${flow.label} preserves the signed query and follows the provider redirect`,
    () =>
      Effect.gen(function* () {
        const assign = vi.fn()
        vi.stubGlobal('location', {
          origin,
          pathname: flow.path,
          href: origin + flow.path + '?' + query,
          search: '?' + query,
          assign,
        })
        const requests: Request[] = []
        const callback = 'https://client.example.com/redirect'
        vi.stubGlobal(
          'fetch',
          async (input: RequestInfo | URL, init?: RequestInit) => {
            requests.push(new Request(input, init))
            return Response.json({ url: callback })
          },
        )
        const play = yield* HtmlPlay.make(
          OAuth.pipe(
            Component.provide(
              ContinueLive.pipe(Layer.provide(FetchHttpClient.layer)),
            ),
          ),
          flow.page,
        )
        yield* play.click(button(flow.label))
        expect(requests).toHaveLength(1)
        const [request] = requests
        assert.isDefined(request)
        expect(request.url).toBe(origin + flow.endpoint)
        expect(request.method).toBe('POST')
        expect(yield* Effect.promise(() => request.json())).toEqual({
          ...flow.body,
          oauth_query: query,
        })
        expect(assign).toHaveBeenCalledWith(callback)
      }).pipe(Effect.scoped, Effect.provide(TestHost.layer())),
  )
}
