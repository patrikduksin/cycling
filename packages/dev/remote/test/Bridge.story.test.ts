import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Queue from 'effect/Queue'
import { readdir, readlink } from 'node:fs/promises'

import { Epoch } from '../../../web/src/Usb/protocol/ids.ts'
import { CODE, startAgent, TOKEN } from './support/agent.ts'
import { fakeRelay, OPEN_SNAPSHOT } from './support/fakeRelay.ts'
import { ptyClient } from './support/ptyClient.ts'

const allBytes = Uint8Array.from({ length: 256 }, (_, i) => i)

test(
  'a console survives a device disconnect and a relay restart, then closes both endpoints when replaced',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
          const agent = yield* startAgent(relay)
          yield* agent.until('epoch 1  port open')
          expect(yield* relay.offered).toEqual(['cycling.v3, auth.' + TOKEN])
          expect(yield* relay.paths).toEqual(['/v3/agent/' + CODE])
          const target = yield* Effect.promise(() => readlink(agent.pty))
          const client = yield* ptyClient(agent.pty)
          const exchange = Effect.gen(function* () {
            yield* client.open
            yield* relay.sendBytes(allBytes)
            expect(yield* client.read(256, 3)).toEqual(allBytes)
            yield* client.write(allBytes)
            const frame = yield* Queue.take(relay.received).pipe(
              Effect.timeout('3 seconds'),
            )
            expect(frame).toEqual({ _tag: 'Console', bytes: allBytes })
            yield* client.close
          })
          yield* exchange
          yield* relay.browser({
            _tag: 'PortChanged',
            status: { epoch: Epoch.make(1), state: { _tag: 'Lost' } },
          })
          yield* agent.until('port lost')
          yield* client.open
          yield* client.write(new TextEncoder().encode('into the gap'))
          yield* client.close
          yield* relay.browser({
            _tag: 'PortChanged',
            status: {
              epoch: Epoch.make(2),
              state: { _tag: 'Open', baud: 115200 },
            },
          })
          expect(yield* agent.until('epoch 2  port open')).toContain(
            'dropped 12 B',
          )
          yield* exchange
          yield* relay.closeAgent(1011)
          yield* agent.until('relay redialing')
          yield* agent.until('epoch 1  port open')
          yield* exchange
          expect(yield* Effect.promise(() => readlink(agent.pty))).toBe(target)
          yield* relay.closeAgent(4410)
          const result = yield* agent.exit
          expect(result.code).toBe(0)
          expect(result.stdout).toContain('another agent joined')
          expect(yield* relay.connections).toBe(2)
          expect(yield* Effect.promise(() => readdir(agent.dir))).toEqual([])
        }),
      ),
    ),
  15_000,
)

test(
  'a stalled terminal sheds excess logs, then a later reader receives fresh bytes',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
          const agent = yield* startAgent(relay)
          yield* agent.until('epoch 1  port open')
          const chunk = new Uint8Array(4096).fill(0x78)
          for (let i = 0; i < 384; i++) yield* relay.sendBytes(chunk)
          yield* relay.browser({
            _tag: 'PortChanged',
            status: {
              epoch: Epoch.make(2),
              state: { _tag: 'Open', baud: 115200 },
            },
          })
          const status = yield* agent.until('epoch 2  port open')
          expect(status).toContain('from device 1.5 MiB')
          expect(status).toMatch(/dropped 1\.\d MiB/)
          const client = yield* ptyClient(agent.pty)
          yield* client.open
          expect(yield* client.drain(1)).toBeLessThan(200 * 1024)
          yield* relay.sendBytes(allBytes)
          expect(yield* client.read(256, 3)).toEqual(allBytes)
          yield* relay.closeAgent(4001)
          const result = yield* agent.exit
          expect(result.code).toBe(0)
          expect(result.stdout).toContain('the visitor left')
        }),
      ),
    ),
  15_000,
)

test('a launcher child receives the local endpoints and keeps its exit status without inheriting the relay token', () =>
  Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
        const agent = yield* startAgent(relay, {
          args: [
            '7kqm-4xp2',
            '--',
            'sh',
            '-c',
            'test -L "$CYCLING_PORT" && test -S "$CYCLING_FLASHER" && env && exit 7; exit 1',
          ],
          env: { AGENT_TOKEN: TOKEN, KEPT: 'yes' },
        })
        const { code, stdout, stderr } = yield* agent.exit
        expect(code).toBe(7)
        expect(stderr).toContain('device   usb-serial 303a:1001')
        expect(stdout).toContain('KEPT=yes')
        expect(stdout).not.toContain('CYCLING_REMOTE_TOKEN')
        expect(stdout + stderr).not.toContain(TOKEN)
        expect(yield* Effect.promise(() => readdir(agent.dir))).toEqual([])
      }),
    ),
  ))

test(
  'the agent refuses invalid credentials and insecure endpoints before connecting',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const relay = yield* fakeRelay({ snapshot: OPEN_SNAPSHOT })
          for (const [env, detail] of [
            [
              { CYCLING_REMOTE_TOKEN: 'x'.repeat(31) },
              'at least 32 characters',
            ],
            [{ CYCLING_REMOTE_RELAY: 'ws://localhost.evil.invalid' }, 'wss://'],
            [{ CYCLING_REMOTE_RELAY: relay.url + '/v1' }, 'with no path'],
          ] as const) {
            const agent = yield* startAgent(relay, { env })
            const { code, stderr } = yield* agent.exit
            expect(code).toBe(2)
            expect(stderr).toContain(detail)
            expect(stderr).not.toContain(TOKEN)
          }
          expect(yield* relay.connections).toBe(0)
        }),
      ),
    ),
  15_000,
)

test(
  'a refusal or the wrong subprotocol stops the agent before launching a child',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          for (const [admission, exitCode, detail] of [
            [4401, 2, 'refused this agent token'],
            [4404, 2, 'no session with that code'],
            [4426, 4, 'another protocol version'],
            [4429, 3, 'relay unreachable'],
            ['token', 3, 'subprotocol'],
          ] as const) {
            const relay = yield* fakeRelay({
              snapshot: OPEN_SNAPSHOT,
              ...(admission === 'token'
                ? { subprotocol: 'auth.' + TOKEN }
                : { admit: () => admission }),
            })
            const agent = yield* startAgent(relay, {
              args: [CODE, '--', 'sh', '-c', 'exit 9'],
            })
            const { code, stderr } = yield* agent.exit
            expect(code).toBe(exitCode)
            expect(stderr).toContain(detail)
            expect(stderr).not.toContain(TOKEN)
            expect(yield* relay.connections).toBe(1)
            expect(yield* Effect.promise(() => readdir(agent.dir))).toEqual([])
          }
        }),
      ),
    ),
  15_000,
)

test(
  'an expired or rejected session stops before the visitor selects a device or opens its port',
  () =>
    Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          for (const [device, waitFor] of [
            [null, 'waiting for the visitor'],
            [OPEN_SNAPSHOT.device, 'CYCLING_FLASHER='],
          ] as const) {
            for (const [close, exit, detail] of [
              [4408, 0, 'session expired'],
              [4401, 2, 'refused this agent token'],
            ] as const) {
              const relay = yield* fakeRelay({
                snapshot: { ...OPEN_SNAPSHOT, device, port: null },
              })
              const agent = yield* startAgent(relay, {
                args: [CODE, '--', 'sh', '-c', 'exit 9'],
              })
              yield* agent.until(waitFor)
              yield* relay.closeAgent(close)
              const result = yield* agent.exit
              expect(result.code).toBe(exit)
              expect(result.stderr).toContain(detail)
              expect(yield* Effect.promise(() => readdir(agent.dir))).toEqual(
                [],
              )
            }
          }
        }),
      ),
    ),
  15_000,
)

test('a USB camera reports its descriptor without creating a serial bridge', () =>
  Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const descriptor = {
          vendorId: 0x22d9,
          productId: 0x2765,
          usbVersion: '2.0',
          deviceClass: 6,
          deviceSubclass: 1,
          deviceProtocol: 1,
          deviceVersion: '4.4.0',
          productName: 'Camera',
        }
        const relay = yield* fakeRelay({
          snapshot: {
            ...OPEN_SNAPSHOT,
            device: { _tag: 'usb', descriptor },
            port: null,
          },
        })
        const agent = yield* startAgent(relay)
        const { code, stdout } = yield* agent.exit
        expect(code).toBe(0)
        expect(JSON.parse(stdout)).toEqual(descriptor)
        expect(yield* Effect.promise(() => readdir(agent.dir))).toEqual([])
      }),
    ),
  ))
