import * as Effect from 'effect/Effect'
import * as Fiber from 'effect/Fiber'
import * as Schedule from 'effect/Schedule'
import * as Schema from 'effect/Schema'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { chromium, type Page } from 'playwright-core'

const RELAY = (process.argv[2] ?? '').replace(/^http/, 'ws').replace(/\/$/, '')
const AGENT_TOKEN = process.env['AGENT_TOKEN'] ?? ''
const SITE = process.argv[3] ?? ''
const SIM = process.env['E2E_SIM'] ?? ''
const SHOTS = process.env['E2E_SHOTS'] ?? ''
/** Set to a MiB count to time one read of that size instead of the flow and chaos runs. */
const BENCH_MIB = process.env['E2E_BENCH_MIB'] ?? ''
/** The simulated chip's READ_FLASH rate for the bench; the C606 manages about 140. */
const BENCH_KBPS = process.env['E2E_BENCH_KBPS'] ?? '140'
const ROOT = new URL('../../../..', import.meta.url).pathname
const DEVICE_SCRIPT = new URL('./e2e_device.py', import.meta.url).pathname

class E2eFailure extends Schema.TaggedError<
  E2eFailure,
  { readonly brand: unique symbol }
>()('E2eFailure', { message: Schema.String }) {}

const fail = (message: string) => Effect.fail(new E2eFailure({ message }))
const say = (line: string) =>
  Effect.sync(() => process.stdout.write(`${line}\n`))
const check = (label: string, ok: boolean, detail: unknown) =>
  ok ? say(`  ok   ${label}`) : fail(`${label}: ${JSON.stringify(detail)}`)

const inUpdateMode = (text: string) =>
  /your device is (in|entering) update mode/i.test(text)
const consoleBack = (text: string) =>
  !inUpdateMode(text) && /open at/i.test(text)

const pageText = (page: Page) =>
  Effect.promise(() => page.locator('body').innerText())

const shoot = (page: Page, name: string) =>
  Effect.promise(() => page.screenshot({ path: join(SHOTS, name + '.png') }))

const until = (
  page: Page,
  label: string,
  ok: (text: string) => boolean,
  seconds = 30,
) =>
  pageText(page).pipe(
    Effect.repeat({ until: ok, schedule: Schedule.spaced('200 millis') }),
    Effect.timeoutOrElse({
      duration: `${seconds} seconds`,
      orElse: () =>
        pageText(page).pipe(
          Effect.flatMap(text =>
            fail(`${label}: page says ${text.slice(0, 400)}`),
          ),
        ),
    }),
  )

const clickButton = (page: Page, name: string) =>
  Effect.promise(() => page.getByRole('button', { name, exact: true }).click())

/** `cycling remote <code> -- python e2e_device.py <mode> <scratch>`; resolves with its exit code and output. */
const remoteRun = (code: string, mode: string, scratch: string) =>
  Effect.acquireRelease(
    Effect.sync(() =>
      Bun.spawn(
        [
          'uv',
          'run',
          '--project',
          'packages/dev/remote/python',
          '--locked',
          'python',
          '-m',
          'cycling_devtools.cli',
          'remote',
          code,
          '--',
          'uv',
          'run',
          '--project',
          'packages/dev/remote/python',
          '--locked',
          'python',
          DEVICE_SCRIPT,
          mode,
          scratch,
        ],
        {
          cwd: ROOT,
          env: {
            ...process.env,
            CYCLING_REMOTE_TOKEN: AGENT_TOKEN,
            CYCLING_REMOTE_RELAY: RELAY,
          },
          stdout: 'pipe',
          stderr: 'pipe',
        },
      ),
    ),
    child => Effect.sync(() => child.kill()),
  ).pipe(
    Effect.map(child => ({
      done: Effect.promise(() =>
        Promise.all([
          child.exited,
          new Response(child.stdout).text(),
          new Response(child.stderr).text(),
        ]),
      ).pipe(
        Effect.map(([exit, stdout, stderr]) => ({ exit, stdout, stderr })),
      ),
    })),
  )

const scratchDir = Effect.acquireRelease(
  Effect.promise(() => mkdtemp(join(tmpdir(), 'e2e-device-'))),
  path => Effect.promise(() => rm(path, { recursive: true, force: true })),
)

const SimState = Schema.Struct({ mode: Schema.String })

const simState = (page: Page) =>
  Effect.promise(() => page.evaluate('globalThis.__sim.state()')).pipe(
    Effect.flatMap(Schema.decodeUnknownEffect(SimState)),
    Effect.orDie,
  )

const connect = (page: Page, query = '') =>
  Effect.gen(function* () {
    yield* Effect.promise(async () => {
      if (query) {
        await page.goto(`${SITE}/connect${query}`)
      } else {
        await page.goto(SITE)
        await page.getByRole('link', { name: 'Share a USB device' }).click()
        await page.waitForURL(SITE + '/connect')
      }
    })
    yield* clickButton(page, 'Connect device')
    const text = yield* until(
      page,
      'a connected session',
      text =>
        /relay\s+connected/i.test(text) &&
        /\b[0-9A-Z]{4}-[0-9A-Z]{4}\b/.test(text),
    )
    const code = /\b([0-9A-Z]{4}-[0-9A-Z]{4})\b/.exec(text)?.[1] ?? ''
    yield* say(`session ${code}`)
    return code
  })

const flow = (page: Page) =>
  Effect.scoped(
    Effect.gen(function* () {
      yield* say(
        'flow: cycling flasher info, read, verify; then enter, read 0x8000, write+verify, readback, reboot',
      )
      const code = yield* connect(page)
      const scratch = yield* scratchDir
      const run = yield* remoteRun(code, 'flow', scratch)
      const done = yield* Effect.forkScoped(run.done)
      yield* Effect.raceFirst(
        until(page, 'update mode', inUpdateMode, 60),
        Fiber.join(done).pipe(
          Effect.flatMap(result =>
            fail(
              `device exited before update mode: ${result.exit} ${result.stderr}`,
            ),
          ),
        ),
      )
      yield* shoot(page, 'e2e-update-mode')
      yield* until(
        page,
        'the consent card',
        text => /wants to write/i.test(text),
        60,
      )
      yield* shoot(page, 'e2e-consent')
      yield* clickButton(page, 'Allow')
      yield* until(page, 'a write', text => /writing/i.test(text), 30)
      yield* shoot(page, 'e2e-write')
      const result = yield* Fiber.join(done)
      yield* say(result.stdout.trim().replace(/^/gm, '  py   '))
      yield* say(
        result.stderr
          .split('\n')
          .filter(line => line.startsWith('flasher:'))
          .join('\n')
          .replace(/^/gm, '  agt  '),
      )
      yield* check('the device task exited 0', result.exit === 0, result)
      yield* until(page, 'the console back', consoleBack, 30)
      yield* shoot(page, 'e2e-after-reboot')
      const state = yield* simState(page)
      yield* check(
        'the simulated chip runs its app',
        state.mode === 'app',
        state,
      )
      const after = yield* pageText(page)
      yield* check(
        'the MAC never reached the page',
        !/02[:-]?00[:-]?00/i.test(after),
        after,
      )
    }),
  )

const chaos = (page: Page) =>
  Effect.scoped(
    Effect.gen(function* () {
      yield* say('chaos: kill the device task mid-read')
      const code = yield* connect(page)
      const scratch = yield* scratchDir
      const run = yield* remoteRun(code, 'long-read', scratch)
      yield* until(
        page,
        'a read under way',
        text => /reading .*: [1-9]\d*%/i.test(text),
        90,
      )
      yield* shoot(page, 'e2e-mid-read')
      const pid = Number(
        yield* Effect.promise(() => Bun.file(join(scratch, 'pid')).text()),
      )
      process.kill(pid, 'SIGKILL')
      yield* say(`  killed the device task (pid ${pid})`)
      const result = yield* run.done
      yield* check(
        'cycling remote mirrors the killed child',
        result.exit !== 0,
        result.exit,
      )
      yield* until(page, 'the console back after Release', consoleBack, 30)
      yield* shoot(page, 'e2e-after-kill')
      const state = yield* simState(page)
      yield* check(
        'the released chip is back in its app, not download mode',
        state.mode === 'app',
        state,
      )
    }),
  )

const uartChip = (page: Page) =>
  Effect.scoped(
    Effect.gen(function* () {
      yield* say(
        'uart: a classic ESP32 behind a CP2102N, through cycling flasher',
      )
      const code = yield* connect(page, '?sim-chip=ESP32')
      const scratch = yield* scratchDir
      const run = yield* remoteRun(code, 'cli', scratch)
      const result = yield* run.done
      yield* say(result.stdout.trim().replace(/^/gm, '  py   '))
      yield* check('the device task exited 0', result.exit === 0, result)
      yield* check(
        'info names the family and leaves security unknown',
        /"family": "ESP32".*"security": null.*"accepts_unsigned": null/.test(
          result.stdout,
        ),
        result.stdout,
      )
      yield* check(
        'Device refuses to work on it',
        result.stdout.includes('cannot report secure boot or flash encryption'),
        result.stdout,
      )
      yield* until(
        page,
        'the console back after an RTS reboot',
        consoleBack,
        30,
      )
      const state = yield* simState(page)
      yield* check('the ESP32 runs its app', state.mode === 'app', state)
    }),
  )

const bench = (page: Page) =>
  Effect.scoped(
    Effect.gen(function* () {
      yield* say(
        `bench: read ${BENCH_MIB} MiB from a chip at ${BENCH_KBPS} KB/s`,
      )
      const code = yield* connect(page, `?sim-read-kbps=${BENCH_KBPS}`)
      const scratch = yield* scratchDir
      const run = yield* remoteRun(code, 'bench', scratch)
      const result = yield* run.done
      yield* say(result.stdout.trim().replace(/^/gm, '  py   '))
      yield* check('the bench read finished', result.exit === 0, result)
    }),
  )

const program = Effect.scoped(
  Effect.gen(function* () {
    if (RELAY === '' || SITE === '' || SIM === '' || SHOTS === '') {
      return yield* fail(
        'usage: E2E_SIM=... E2E_SHOTS=... bun packages/dev/remote/test/e2e-page.ts <relay-url> <site-origin>',
      )
    }
    const executablePath = Bun.which('chromium') ?? Bun.which('google-chrome')
    if (!executablePath) return yield* fail('Chromium is required')
    const browser = yield* Effect.acquireRelease(
      Effect.promise(() => chromium.launch({ executablePath })),
      browser => Effect.promise(() => browser.close()),
    )
    const page = yield* Effect.promise(() =>
      browser.newPage({
        viewport: { width: 900, height: 900 },
        colorScheme: 'dark',
      }),
    )
    page.setDefaultTimeout(10000)
    yield* Effect.promise(() => page.addInitScript({ path: SIM }))
    yield* Effect.promise(() => page.addInitScript('sessionStorage.clear()'))
    if (BENCH_MIB !== '') {
      return yield* bench(page)
    }
    yield* flow(page)
    yield* chaos(page)
    yield* uartChip(page)
    yield* say('all steps held')
  }),
)

void Effect.runPromiseExit(program).then(exit => {
  if (exit._tag === 'Failure') {
    process.stderr.write(`FAILED: ${String(exit.cause)}\n`)
    process.exit(1)
  }
  process.exit(0)
})
