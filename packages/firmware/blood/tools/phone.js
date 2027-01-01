export async function withPhone(command, use) {
  const child = Bun.spawn([...command, '--phone'], { stdin: 'pipe', stdout: 'pipe', stderr: 'inherit' })
  const reader = child.stdout.getReader()
  let pending = Buffer.alloc(0)
  async function take(size) {
    while (pending.length < size) {
      const { done, value } = await reader.read()
      if (done) throw new Error('incomplete phone response')
      pending = Buffer.concat([pending, value])
    }
    const bytes = pending.subarray(0, size)
    pending = pending.subarray(size)
    return bytes
  }
  async function request(url, method = 'GET', payload = '') {
    const data = Buffer.from(payload)
    const content = data.length ? 'Content-Type: application/json\r\n' : ''
    const head = Buffer.from(`${method} ${url} HTTP/1.1\r\nHost: vana\r\nContent-Length: ${data.length}\r\n${content}\r\n`)
    const wire = Buffer.concat([head, data])
    for (let at = 0; at < wire.length; at += 254) {
      const part = wire.subarray(at, at + 254)
      child.stdin.write(Uint8Array.of(part.length, 0))
      child.stdin.write(part)
    }
    await child.stdin.flush()
    const parts = []
    for (;;) {
      const length = (await take(2)).readUInt16LE()
      if (length === 0) break
      if (length > 254) throw new Error('oversize phone frame')
      parts.push(await take(length))
    }
    const reply = Buffer.concat(parts)
    const end = reply.indexOf('\r\n\r\n')
    if (end < 0) throw new Error('incomplete response headers')
    const [line, ...fields] = reply.toString('ascii', 0, end).split('\r\n')
    const status = Number(line.split(' ')[1])
    const headers = new Headers()
    for (const field of fields) {
      const colon = field.indexOf(':')
      headers.append(field.slice(0, colon), field.slice(colon + 1).trim())
    }
    const body = reply.subarray(end + 4)
    if (headers.get('Content-Length') !== String(body.length)) throw new Error('wrong response length')
    return new Response(body.length ? body : null, { status, headers })
  }
  try {
    await use(request)
  } finally {
    child.stdin.end()
    if (await child.exited !== 0) throw new Error('phone session failed')
  }
}

if (import.meta.main) {
  await withPhone(Bun.argv.slice(2), async request => {
    console.log(await (await request('/api/activities')).json())
  })
}
