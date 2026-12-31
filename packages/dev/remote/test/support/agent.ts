import * as Effect from 'effect/Effect'
import * as Fiber from 'effect/Fiber'
import * as Queue from 'effect/Queue'
import * as Stream from 'effect/Stream'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { Code } from '../../../../web/src/Usb/protocol/ids.ts'
import { sessionPaths } from '../../Bridge.ts'
import type { FakeRelay } from './fakeRelay.ts'

export const TOKEN = 'test-token-0123456789abcdef-0123456789'
export const CODE = Code.make('7KQM4XP2')

/** Launch the real agent. Wait for CLI output before using either local endpoint. */
export const startAgent = (
  relay: FakeRelay,
  options: {
    readonly args?: ReadonlyArray<string>
    readonly env?: Readonly<Record<string, string>>
  } = {},
) =>
  Effect.gen(function* () {
    const dir = yield* Effect.acquireRelease(
      Effect.promise(() => mkdtemp(join(tmpdir(), 'agent-'))),
      path => Effect.promise(() => rm(path, { recursive: true, force: true })),
    )
    const child = yield* Effect.acquireRelease(
      Effect.sync(() =>
        Bun.spawn(
          [
            process.execPath,
            join(import.meta.dir, '../../main.ts'),
            ...(options.args ?? [CODE]),
          ],
          {
            env: {
              ...process.env,
              CYCLING_REMOTE_TOKEN: TOKEN,
              CYCLING_REMOTE_DIR: dir,
              CYCLING_REMOTE_RELAY: relay.url,
              ...options.env,
            },
            stdout: 'pipe',
            stderr: 'pipe',
          },
        ),
      ),
      child =>
        Effect.promise(async () => {
          child.kill()
          await child.exited
        }),
    )
    const lines = yield* Queue.unbounded<string>()
    const capture = (bytes: ReadableStream<Uint8Array>) =>
      Stream.fromReadableStream({
        evaluate: () => bytes,
        onError: String,
      }).pipe(
        Stream.decodeText,
        Stream.splitLines,
        Stream.tap(line => Queue.offer(lines, line)),
        Stream.runCollect,
        Effect.map(output => output.join('\n')),
        Effect.forkScoped,
      )
    const stdout = yield* capture(child.stdout)
    const stderr = yield* capture(child.stderr)
    const paths = sessionPaths(dir, CODE)
    return {
      dir,
      pty: paths.port,
      flasher: paths.flasher,
      until: (text: string) =>
        Queue.take(lines).pipe(
          Effect.repeat({ until: line => line.includes(text) }),
          Effect.timeout('5 seconds'),
        ),
      exit: Effect.all({
        code: Effect.promise(() => child.exited),
        stdout: Fiber.join(stdout),
        stderr: Fiber.join(stderr),
      }).pipe(Effect.timeout('5 seconds')),
    }
  })
