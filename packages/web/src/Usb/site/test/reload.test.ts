import { afterEach, beforeEach, expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Option from 'effect/Option'

import { readStoredSession } from '../storage.ts'
import { mount, run } from './device.ts'
import {
  baud,
  epoch,
  identity,
  session,
  button,
  text,
  welcomeFlags,
} from './fixtures.ts'

const entries = new Map<string, string>()
const original = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage')

beforeEach(() => {
  entries.clear()
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true,
    value: {
      getItem: (key: string) => entries.get(key) ?? null,
      setItem: (key: string, value: string) => entries.set(key, value),
      removeItem: (key: string) => entries.delete(key),
    },
  })
})

afterEach(() => {
  if (original === undefined) {
    Reflect.deleteProperty(globalThis, 'sessionStorage')
  } else {
    Object.defineProperty(globalThis, 'sessionStorage', original)
  }
})

const stored = {
  session,
  identity,
  baud: baud(921_600),
  epoch: epoch(3),
  writesAllowed: true,
}

const reload = Effect.gen(function* () {
  const saved = yield* readStoredSession
  return yield* mount({ flags: { ...welcomeFlags(), stored: saved } })
})
test('reload restores the code, baud and consent, advances the epoch, then disconnect erases access', () =>
  run(
    Effect.gen(function* () {
      entries.set('cycling.remote.session', JSON.stringify(stored))
      const { play } = yield* reload
      yield* play.expect(text('7KQM-4XP2')).toExist()
      yield* play.expect(text('open at 921600')).toExist()
      expect(yield* readStoredSession).toEqual(
        Option.some({ ...stored, epoch: epoch(4) }),
      )
      expect(JSON.parse([...entries.values()].join(''))).toEqual({
        ...stored,
        epoch: 4,
      })
      yield* play.click(button('Disconnect'))
      expect(entries.size).toBe(0)
      const fresh = yield* reload
      yield* fresh.play.expect(button('Connect device')).toBeEnabled()
    }),
  ))
test.each(['corrupt', 'blocked'])(
  'sharing stays available with %s browser storage',
  mode =>
    run(
      Effect.gen(function* () {
        if (mode === 'corrupt')
          entries.set('cycling.remote.session', '{"session":{"code":"nope"}}')
        else
          Object.defineProperty(globalThis, 'sessionStorage', {
            configurable: true,
            get() {
              throw new DOMException('blocked', 'SecurityError')
            },
          })
        const { play } = yield* reload
        yield* play.click(button('Connect device'))
        yield* play.expect(text('open at 115200')).toExist()
        if (mode === 'corrupt')
          expect(Option.isSome(yield* readStoredSession)).toBe(true)
        yield* play.click(button('Disconnect'))
        yield* play.expect(text('Session ended')).toExist()
        expect(yield* readStoredSession).toEqual(Option.none())
      }),
    ),
)
