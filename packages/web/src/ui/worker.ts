interface Fetcher {
  fetch(request: Request): Promise<Response>
}

interface Env {
  readonly CYCLING: Fetcher
  readonly ASSETS: Fetcher
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname, origin } = new URL(request.url)
    // A provider redirect chain stays cross-site in Chromium. Commit a
    // same-origin document before the first read of the new Strict cookie.
    if (
      request.method === 'GET' &&
      request.headers.get('sec-fetch-mode') === 'navigate' &&
      pathname.startsWith('/api/auth/callback/')
    ) {
      const result = await env.CYCLING.fetch(request)
      const location = result.headers.get('location')
      if (
        result.status !== 302 ||
        !location ||
        !result.headers
          .getSetCookie()
          .some(cookie =>
            /^(?:__Secure-)?better-auth\.session_token=[^;]+;/.test(cookie),
          )
      )
        return result
      const next = new URL(location, origin)
      if (next.origin !== origin) return result
      const headers = new Headers({
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store',
        'Referrer-Policy': 'no-referrer',
        'Content-Security-Policy':
          "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        Refresh: '0; url=' + next.href,
      })
      for (const cookie of result.headers.getSetCookie())
        headers.append('Set-Cookie', cookie)
      return new Response('', { headers })
    }
    if (
      pathname === '/api' ||
      pathname.startsWith('/api/') ||
      pathname === '/mcp' ||
      pathname.startsWith('/.well-known/')
    )
      return env.CYCLING.fetch(request)
    const shell = () =>
      env.ASSETS.fetch(
        new Request(origin + '/', {
          method: request.method,
          headers: { accept: 'text/html' },
        }),
      )
    if (pathname === '/connect' || pathname === '/connect/') {
      if (request.method !== 'GET' && request.method !== 'HEAD')
        return new Response(null, {
          status: 405,
          headers: { allow: 'GET, HEAD' },
        })
      const page = await shell()
      if (!page.ok) return page
      const headers = new Headers(page.headers)
      headers.set(
        'Content-Security-Policy',
        "frame-ancestors 'none'; base-uri 'none'",
      )
      return new Response(page.body, {
        status: page.status,
        headers,
      })
    }
    if (
      pathname !== '/oauth/phone' &&
      pathname !== '/oauth/login' &&
      pathname !== '/oauth/consent'
    )
      return env.ASSETS.fetch(request)

    const context = await env.CYCLING.fetch(request)
    if (!context.ok) return context
    const props = encodeURIComponent(await context.text())
    const html = await shell()
    if (!html.ok) return html
    const page = new HTMLRewriter()
      .on('#app', {
        element: el => {
          el.setAttribute('data-request', props)
        },
      })
      .transform(html)
    page.headers.set('Cache-Control', 'no-store')
    page.headers.set('Referrer-Policy', 'no-referrer')
    page.headers.set(
      'Content-Security-Policy',
      "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    )
    return page
  },
}
