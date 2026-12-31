import { expect, test } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Schedule from 'effect/Schedule'
import * as Stream from 'effect/Stream'

import { md5Hex, open, PIECE_RETRIES, READ_PIECE_BYTES } from '../Flasher.ts'
import {
  consoleText,
  noise,
  portOf,
  readAll,
  simulator,
  WATCHDOG_MS,
} from './harness.ts'
import { FLASH_BYTES, OP } from './sim/device.ts'

const sim = simulator()

const boards = [
  {
    chip: 'ESP32-S3',
    link: 'USB-Serial-JTAG',
    described: {
      family: 'ESP32-S3',
      model: 'ESP32-S3 (QFN56)',
      revision: 'v0.0',
      features: ['Wi-Fi', 'BLE'],
      usb: { vendorId: 0x303a, productId: 0x1001 },
      security: { _tag: 'Known', secureBoot: true, flashEncryption: true },
    },
    bootloader: 0,
    rebootCause: '0x10 (RTCWDT_RTC_RST)',
    enumerations: 2,
  },
  {
    chip: 'ESP32-C3',
    link: 'USB-Serial-JTAG',
    described: {
      family: 'ESP32-C3',
      model: 'ESP32-C3 (QFN32)',
      revision: 'v0.0',
      features: ['Wi-Fi', 'BLE'],
      usb: { vendorId: 0x303a, productId: 0x1001 },
      security: { _tag: 'Known', secureBoot: false, flashEncryption: false },
    },
    bootloader: 0,
    rebootCause: '0x10 (RTCWDT_RTC_RST)',
    enumerations: 2,
  },
  {
    chip: 'ESP32',
    link: 'a CP2102N UART bridge',
    described: {
      family: 'ESP32',
      model: 'ESP32-D0WDQ6',
      revision: '0',
      features: ['Wi-Fi', 'BT', 'Dual Core', 'Coding Scheme None'],
      usb: { vendorId: 0x10c4, productId: 0xea60 },
      security: { _tag: 'Unknown' },
    },
    bootloader: 0x1000,
    rebootCause: '0x1 (POWERON_RESET)',
    enumerations: 1,
  },
] as const

test.each(boards)(
  'inspect $chip over $link, recover a corrupted backup piece and return to the console',
  async board => {
    const device = sim({
      chip: board.chip,
      watchdogMs: WATCHDOG_MS,
      flash: noise(FLASH_BYTES, 20),
      secureBoot: board.chip === 'ESP32-S3',
      flashCryptCnt: board.chip === 'ESP32-S3' ? 0b111 : 0b11,
    })
    const port = portOf(device)
    const rebooted =
      board.enumerations === 1 ? Promise.resolve(port) : device.nextPort()
    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const session = yield* open(port, { entry: 'reset' })
          expect(session.chip).toEqual({
            ...board.described,
            mac: '020000123456',
            crystalMhz: 40,
            flash: { manufacturer: 0x20, device: 0x4018, bytes: FLASH_BYTES },
          })
          expect(session.bootloaderOffset).toBe(board.bootloader)
          yield* Effect.sleep(WATCHDOG_MS * 2)
          expect(device.state()).toMatchObject({ mode: 'stub', resets: 0 })
          const size = READ_PIECE_BYTES * 2 + 100
          const address = session.chip.flash.bytes - size
          device.corruptReads(address + READ_PIECE_BYTES, 1, 1)
          const bytes = yield* readAll(session, address, size)
          expect(md5Hex(bytes)).toBe(device.flashMd5(address, size))
          expect(yield* session.digest({ address, size })).toBe(md5Hex(bytes))

          yield* session.reboot
          if (board.enumerations === 2) yield* session.lost
          yield* Effect.repeat(
            Effect.sync(() => device.state().mode),
            {
              until: mode => mode === 'app',
              schedule: Schedule.spaced(20),
            },
          ).pipe(Effect.timeout('2 seconds'))
        }),
      ),
    )
    const text = await consoleText(await rebooted, /uptime_ms/, 2000)
    expect(text).toContain('"uptime_ms"')
    expect(text).not.toContain('waiting for download')
    expect(device.state()).toMatchObject({
      mode: 'app',
      lastReset: board.rebootCause,
      enumerations: board.enumerations,
    })
  },
)

test('reconnect after USB re-enumeration, back up all 16 MiB, update a slot and verify the untouched boot area', async () => {
  const device = sim({
    flash: noise(FLASH_BYTES, 1),
    reenumerateOnEntry: true,
    reenumerateMs: 100,
    flashCryptCnt: 0b11,
  })
  const next = device.nextPort()
  const lost = await Effect.runPromise(
    Effect.flip(Effect.scoped(open(portOf(device), { entry: 'reset' }))),
  )
  expect(lost.reason).toBe('portLost')

  const port = await next
  const lines = await Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const session = yield* open(port, { entry: 'noReset' })
        expect(session.chip.security).toEqual({
          _tag: 'Known',
          secureBoot: false,
          flashEncryption: false,
        })
        const backup = yield* readAll(session, 0, FLASH_BYTES)
        expect(md5Hex(backup)).toBe(device.flashMd5(0, FLASH_BYTES))
        expect(yield* session.digest({ address: 0, size: FLASH_BYTES })).toBe(
          md5Hex(backup),
        )

        const address = 0x410000
        const image = noise(2 * 1024 * 1024, 6)
        const progress = yield* Stream.runCollect(session.write(address, image))
        expect(progress.at(-1)).toBe(image.length)
        expect(
          progress.every((done, i) => done >= (progress[i - 1] ?? 0)),
        ).toBe(true)
        expect(yield* session.digest({ address, size: image.length })).toBe(
          md5Hex(image),
        )
        expect(device.flashMd5(address, image.length)).toBe(md5Hex(image))
        expect(device.flashMd5(0, address)).toBe(
          md5Hex(backup.subarray(0, address)),
        )
        expect(
          device.flashMd5(
            address + image.length,
            FLASH_BYTES - address - image.length,
          ),
        ).toBe(md5Hex(backup.subarray(address + image.length)))
        return session.log
      }),
    ),
  )
  const text = (await Effect.runPromise(Stream.runCollect(lines))).join('\n')
  expect(text).toContain('Stub running')
  expect(text).not.toMatch(/02[:-]?00[:-]?00[:-]?12[:-]?34[:-]?56/i)
  expect(device.state()).toMatchObject({ mode: 'app', resets: 1 })
  expect(port.readable).toBeNull()
  expect(port.connected).toBe(false)
}, 600_000)

test('a smaller chip refuses an oversized image without wrapping into the bootloader, then allows a valid backup', async () => {
  const flash = noise(4 * 1024 * 1024, 12)
  const before = md5Hex(flash)
  const device = sim({ flash })
  const region = { address: 0x3f0000, size: 0x20000 }
  await Effect.runPromise(
    Effect.scoped(
      Effect.gen(function* () {
        const session = yield* open(portOf(device), { entry: 'reset' })
        const image = noise(region.size, 13)
        expect(
          (yield* Effect.flip(
            Stream.runDrain(session.write(region.address, image)),
          )).reason,
        ).toBe('pastFlash')
        expect(
          (yield* Effect.flip(Stream.runDrain(session.read(region)))).reason,
        ).toBe('pastFlash')
        expect((yield* Effect.flip(session.digest(region))).reason).toBe(
          'pastFlash',
        )
        const backup = yield* readAll(session, region.address, 0x10000)
        expect(md5Hex(backup)).toBe(device.flashMd5(region.address, 0x10000))
      }),
    ),
  )
  expect(device.flashMd5(0, flash.length)).toBe(before)
  expect(device.state().mode).toBe('app')
})

test('persistent corruption stops a backup before the damaged piece reaches the caller', async () => {
  const device = sim({ flash: noise(FLASH_BYTES, 4) })
  device.corruptReads(READ_PIECE_BYTES, 1, PIECE_RETRIES + 1)
  let copied = 0
  const failed = await Effect.runPromise(
    Effect.flip(
      Effect.scoped(
        Effect.gen(function* () {
          const session = yield* open(portOf(device), { entry: 'reset' })
          yield* Stream.runForEach(
            session.read({ address: 0, size: FLASH_BYTES }),
            event =>
              Effect.sync(() => {
                if (event._tag === 'Piece') copied += event.bytes.length
              }),
          )
        }),
      ),
    ),
  )
  expect(failed.reason).toBe('digestMismatch')
  expect(copied).toBe(READ_PIECE_BYTES)
  expect(device.state()).toMatchObject({ mode: 'app', resets: 1 })
})

test('unplugging during backup reports port loss and releases the session immediately', async () => {
  const device = sim()
  let unpluggedAt = 0
  const failed = await Effect.runPromise(
    Effect.flip(
      Effect.scoped(
        Effect.gen(function* () {
          const session = yield* open(portOf(device), { entry: 'reset' })
          yield* Stream.runForEach(
            session.read({ address: 0, size: FLASH_BYTES }),
            event =>
              Effect.sync(() => {
                if (event._tag === 'Piece' && unpluggedAt === 0) {
                  device.unplug()
                  unpluggedAt = Date.now()
                }
              }),
          )
        }),
      ),
    ),
  )
  expect(failed.reason).toBe('portLost')
  expect(Date.now() - unpluggedAt).toBeLessThan(1000)
  expect(device.state().mode).toBe('unplugged')
})

test.each(['read', 'write'] as const)(
  'leaving during a slow %s stops transfer before the recovery reset',
  async operation => {
    const device = sim({ replyDelayMs: 30 })
    const closed = await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const session = yield* open(portOf(device), { entry: 'reset' })
          // Stop consuming the stream as soon as the first block arrives.
          if (operation === 'write') {
            const first = yield* session
              .write(0x400000, noise(4 * 1024 * 1024, 11))
              .pipe(
                Stream.filter(done => done > 0),
                Stream.runHead,
              )
            expect(first._tag).toBe('Some')
          } else {
            const first = yield* Stream.runHead(
              session.read({ address: 0, size: FLASH_BYTES }),
            )
            expect(first._tag).toBe('Some')
          }
          return Date.now()
        }),
      ),
    )
    expect(Date.now() - closed).toBeLessThan(2000)
    if (operation === 'write') {
      const commands = device.commands()
      const afterWrite = commands.slice(
        commands.lastIndexOf(OP.FLASH_DEFL_BEGIN),
      )
      const recovery = afterWrite.indexOf(OP.WRITE_REG)
      expect(afterWrite.slice(0, recovery)).toContain(OP.FLASH_DEFL_DATA)
      expect(recovery).toBeGreaterThan(0)
      expect(afterWrite.slice(recovery)).not.toContain(OP.FLASH_DEFL_DATA)
    }
    expect(device.state()).toMatchObject({ mode: 'app', resets: 1 })
  },
)
