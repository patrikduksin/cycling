// The phone page's own functions, cut out of index.html and run against fakes.
// apps/vana's `the_phone_page_scripts_pass_their_tests` runs this under cargo t.
import { describe, expect, test } from 'bun:test'

const html = await Bun.file(new URL('../src/index.html', import.meta.url)).text()
const between = (start, end) => html.slice(html.indexOf(start), html.indexOf(end))

describe('FIT CRC', () => {
  const fitCrc = new Function(between('const FIT_CRC', 'async function keepRide') + '\nreturn fitCrc;')()
  // FIT protocol, "Cyclic Redundancy Check": a nibble table, low nibble first.
  const TABLE = [
    0x0000, 0xcc01, 0xd801, 0x1400, 0xf001, 0x3c00, 0x2800, 0xe401, 0xa001, 0x6c00, 0x7800, 0xb401, 0x5000,
    0x9c01, 0x8801, 0x4400,
  ]
  const reference = (data) => {
    let crc = 0
    for (const byte of data) {
      for (const nibble of [byte & 0xf, byte >> 4]) crc = ((crc >> 4) & 0x0fff) ^ TABLE[crc & 0xf] ^ TABLE[nibble]
    }
    return crc
  }
  let seed = 398
  const random = (below) => {
    seed = (seed * 1103515245 + 12345) % 2 ** 31
    return seed % below
  }
  const bytes = (length) => Uint8Array.from({ length }, () => random(256))

  test('the page computes FIT CRC and a whole file checks out', () => {
    const bodies = [new Uint8Array(), new TextEncoder().encode('.FIT'), Uint8Array.from({ length: 256 }, (_, i) => i)]
    for (let n = 0; n < 20; n += 1) bodies.push(bytes(1 + random(599)))
    expect(bodies.map(fitCrc)).toEqual(bodies.map(reference))
    const body = bytes(300)
    const crc = reference(body)
    expect(fitCrc(Uint8Array.from([...body, crc & 0xff, crc >> 8]))).toBe(0)
  })
})

describe('Clear rides', () => {
  const source = between('async function clearRides', 'function clearRow')
  const clearRides = async (...answers) => {
    const seen = []
    const requests = []
    const button = { disabled: false }
    const note = { className: '', textContent: '' }
    let reloaded = false
    const api = async (path, options = {}) => {
      requests.push(`${options.method || 'GET'} ${path}`)
      seen.push({ note: note.textContent, disabled: button.disabled })
      const answer = answers.shift()
      if (answer.error) throw new Error(answer.error)
      return answer
    }
    const run = new Function('api', 'setTimeout', 'load', source + '\nreturn clearRides;')(
      api,
      (resume) => resume(),
      () => {
        reloaded = true
      },
    )
    await run(button, note)
    return { seen, requests, reloaded, button, note }
  }

  test('the page waits on the device and BACK keeps the rides', async () => {
    const run = await clearRides({ clear: 'asking' }, { clear: 'asking' }, { clear: 'kept' })
    expect(run.requests).toEqual(['DELETE /api/activities', 'GET /api/status', 'GET /api/status'])
    expect(run.seen.slice(1)).toEqual([{ note: 'Confirm on the device.', disabled: true }, { note: 'Confirm on the device.', disabled: true }])
    expect(run.note).toEqual({ className: 'note', textContent: 'Rides kept.' })
    expect(run.button).toEqual({ disabled: false })
    expect(run.reloaded).toBe(false)
  })

  test('a clear reloads the list', async () => {
    expect((await clearRides({ clear: 'asking' }, { clear: 'clearing' }, { clear: 'cleared' })).reloaded).toBe(true)
    const synced = await clearRides({ clear: 'clearing' }, { clear: 'cleared' })
    expect(synced.reloaded).toBe(true)
    expect(synced.seen[1].note).toBe('Clearing…')
    expect((await clearRides({ clear: 'asking' }, { clear: null })).reloaded).toBe(true)
  })

  test('errors use the note and bring the button back', async () => {
    const refused = await clearRides({ error: 'Device answered 409' })
    expect(refused.note).toEqual({ className: 'note alert', textContent: 'Device answered 409' })
    expect(refused.button).toEqual({ disabled: false })
    const failed = await clearRides({ clear: 'clearing' }, { clear: 'failed' })
    expect(failed.note.textContent).toBe('VANA could not clear its rides.')
    expect(failed.reloaded).toBe(false)
  })
})

describe('Ride list', () => {
  const source = between('function el(', "let showing = '';")

  class Node {}
  class Text extends Node {
    constructor(text) {
      super()
      this.text = text
    }
    get textContent() {
      return this.text
    }
  }

  const render = async (status, rides, click = 0) => {
    const downloads = []
    const requests = []
    class Element extends Node {
      constructor(tag) {
        super()
        this.tagName = tag.toUpperCase()
        this.attributes = {}
        this.children = []
        this.listeners = {}
        this.className = ''
        this.classList = { toggle: () => {} }
      }
      setAttribute(key, value) {
        this.attributes[key] = String(value)
      }
      removeAttribute(key) {
        delete this.attributes[key]
      }
      get href() {
        return this.attributes.href
      }
      set href(value) {
        this.attributes.href = value
      }
      addEventListener(type, listener) {
        this.listeners[type] = listener
      }
      append(...nodes) {
        this.children.push(...nodes)
      }
      replaceChildren(...nodes) {
        this.children = nodes
      }
      remove() {}
      click() {
        downloads.push({ href: this.href, download: this.attributes.download })
      }
      get textContent() {
        return this.children.map((child) => child.textContent).join('')
      }
      set textContent(text) {
        this.children = [new Text(text)]
      }
      *walk() {
        yield this
        for (const child of this.children) if (child instanceof Element) yield* child.walk()
      }
    }
    const elements = { status: new Element('div'), list: new Element('div'), foot: new Element('span') }
    const document = {
      createElement: (tag) => new Element(tag),
      createTextNode: (text) => new Text(text),
      body: new Element('body'),
    }
    const answers = {
      '/api/status': status,
      '/api/activities': { indexing: false, activities: rides },
      '/api/synced': null,
    }
    const api = async (path, options = {}) => {
      const bare = path.split('?')[0]
      requests.push(`${options.method || 'GET'} ${bare}`)
      if (!(bare in answers)) throw new Error('not here')
      return answers[bare]
    }
    const fetch = async (url) => {
      requests.push(`FETCH ${url}`)
      // A FIT header, a little record data, and the trailer the page checks.
      const data = Uint8Array.from([14, 32, 0, 0, 0, 0, 0, 0, 46, 70, 73, 84, 0, 0, 1, 2, 3, 4])
      const crc = page.fitCrc(data)
      const body = Uint8Array.from([...data, crc & 0xff, crc >> 8])
      return {
        status: 200,
        ok: true,
        headers: { get: (name) => (name === 'X-Receipt' ? '7' : null) },
        arrayBuffer: async () => body.buffer,
      }
    }
    const URL = { createObjectURL: () => 'blob:ride', revokeObjectURL: () => {} }
    class Blob {}
    const page = new Function(
      'document', 'Node', 'api', 'fetch', 'URL', 'Blob', 'token', '$', 'location', 'setTimeout',
      source + '\nreturn { load, fitCrc };',
    )(document, Node, api, fetch, URL, Blob, 'token', (id) => elements[id], { hash: '' }, () => {})

    const saves = (root) =>
      [...root.walk()].filter((node) => ['A', 'BUTTON'].includes(node.tagName) && node.textContent === 'Download .fit')
    const describe = (node) => ({ tag: node.tagName, href: node.href || null, download: node.attributes.download ?? null })

    await page.load()
    const list = elements.list
    const shown = saves(list).map(describe)
    const clear = [...list.walk()].some((node) => node.textContent === 'Clear rides')
    const notes = []
    for (let n = 0; n < click; n += 1) {
      await saves(list)[0].listeners.click()
      await new Promise((resume) => setImmediate(resume))
      notes.push(
        [...list.walk()]
          .filter((node) => node.className.startsWith('note') && node.textContent)
          .map((node) => node.textContent)
          .join(' | '),
      )
    }
    return { shown, clear, requests, downloads, notes }
  }

  const ride = (fields = {}) => ({
    id: 'i1-1',
    ride: 1,
    medium: 'internal',
    start: 1792249200,
    duration_s: 9,
    distance_m: null,
    gps: false,
    power: false,
    heart: true,
    end: 'finished',
    unsaved: false,
    ...fields,
  })
  const VOLATILE = { volatile: true, ftp: 250, lthr: 170 }
  const DURABLE = { volatile: false, ftp: 250, lthr: 170 }
  const LINK = { tag: 'A', href: '/api/activities/i1-1.fit', download: '' }

  test('a durable device offers no clear and plain downloads', async () => {
    const run = await render(DURABLE, [ride()])
    expect(run.clear).toBe(false)
    expect(run.shown).toEqual([LINK])
  })

  test('a volatile device offers Clear rides when it holds any', async () => {
    expect((await render(VOLATILE, [ride()])).clear).toBe(true)
    expect((await render(VOLATILE, [])).clear).toBe(false)
  })

  test('a synced ride in memory downloads like any other', async () => {
    expect((await render(VOLATILE, [ride({ unsaved: false })])).shown).toEqual([LINK])
  })

  test('an unsaved ride is kept once and then downloads plainly', async () => {
    const run = await render(VOLATILE, [ride({ unsaved: true })], 2)
    expect(run.shown).toEqual([{ tag: 'BUTTON', href: null, download: null }])
    expect(run.requests.filter((request) => !request.startsWith('GET'))).toEqual([
      'PUT /api/time',
      'FETCH /api/activities/i1-1.fit',
      'POST /api/synced',
    ])
    expect(run.downloads).toEqual([
      { href: 'blob:ride', download: 'i1-1.fit' },
      { href: '/api/activities/i1-1.fit', download: '' },
    ])
    expect(run.notes).toEqual(Array(2).fill('Saved to this phone. VANA no longer needs to keep it.'))
  })
})
