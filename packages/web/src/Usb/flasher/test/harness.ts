import { afterEach, expect, setDefaultTimeout } from 'bun:test'
import * as Effect from 'effect/Effect'
import * as Stream from 'effect/Stream'

import {
  type FlasherError,
  md5Hex,
  READ_PIECE_BYTES,
  type Session,
} from '../Flasher.ts'
import { SimDevice, type SimOptions } from './sim/device.ts'
import type { FakeSerialPort } from './sim/port.ts'

export const MAC = '02:00:00:12:34:56'

/** A short RTC WDT, so the watchdog cases take about a second of wall clock. */
export const WATCHDOG_MS = 500

export const simulator = (): ((options?: SimOptions) => SimDevice) => {
  setDefaultTimeout(30_000)
  const devices: Array<SimDevice> = []
  afterEach(() => {
    for (const device of devices.splice(0)) {
      device.dispose()
    }
  })
  return (options = {}) => {
    const device = new SimDevice({ mac: MAC, ...options })
    devices.push(device)
    return device
  }
}

/** Deterministic noise, so a dropped or shifted byte cannot go unnoticed. */
export const noise = (length: number, seed: number): Uint8Array => {
  const words = new Uint32Array(Math.ceil(length / 4))
  let state = seed >>> 0 || 1
  for (let i = 0; i < words.length; i++) {
    state ^= state << 13
    state ^= state >>> 17
    state ^= state << 5
    words[i] = state >>> 0
  }
  return new Uint8Array(words.buffer, 0, length)
}

export const portOf = (device: SimDevice): FakeSerialPort => {
  const port = device.current()
  if (port === undefined) {
    throw new Error('the sim has no port enumerated')
  }
  return port
}

export const readAll = (
  session: Session,
  address: number,
  size: number,
): Effect.Effect<Uint8Array, FlasherError> =>
  Effect.gen(function* () {
    const assembled = new Uint8Array(size)
    let copied = 0
    let progress = 0
    let digest: string | undefined
    yield* Stream.runForEach(session.read({ address, size }), event =>
      Effect.sync(() => {
        if (event._tag === 'Piece') {
          expect(event.offset).toBe(copied)
          expect(event.offset).toBe(progress)
          expect(event.bytes.length).toBe(
            Math.min(READ_PIECE_BYTES, size - copied),
          )
          assembled.set(event.bytes, event.offset)
          copied += event.bytes.length
        } else if (event._tag === 'Progress') {
          expect(event.done).toBe(copied)
          progress = event.done
        } else {
          expect(progress).toBe(size)
          digest = event.md5
        }
      }),
    )
    expect(digest).toBe(md5Hex(assembled))
    return assembled
  })

/** Reads what the port prints until `until` matches or `ms` passes. */
export const consoleText = async (
  port: SerialPort,
  until: RegExp,
  ms: number,
): Promise<string> => {
  await port.open({ baudRate: 115200 })
  const readable = port.readable
  if (readable === null) {
    throw new Error('the reopened port has no readable')
  }
  const reader = readable.getReader()
  const decoder = new TextDecoder()
  let text = ''
  let timer: ReturnType<typeof setTimeout> | undefined
  const deadline = new Promise<undefined>(resolve => {
    timer = setTimeout(() => resolve(undefined), ms)
  })
  while (!until.test(text)) {
    const chunk = await Promise.race([reader.read(), deadline])
    if (chunk === undefined || chunk.done) {
      break
    }
    text += decoder.decode(chunk.value)
  }
  clearTimeout(timer)
  await reader.cancel()
  reader.releaseLock()
  await port.close()
  return text
}
