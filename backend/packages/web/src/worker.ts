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
    if (
      pathname === '/api' ||
      pathname.startsWith('/api/') ||
      pathname === '/mcp' ||
      pathname.startsWith('/.well-known/')
    )
      return env.CYCLING.fetch(request)
    if (pathname !== '/oauth/login' && pathname !== '/oauth/consent')
      return env.ASSETS.fetch(request)

    // The server verifies the signed query and session before we serve the app.
    const context = await env.CYCLING.fetch(request)
    if (!context.ok) return context
    const props = encodeURIComponent(await context.text())
    const shell = await env.ASSETS.fetch(
      new Request(origin + '/', {
        headers: { accept: 'text/html' },
      }),
    )
    if (!shell.ok) return shell
    const page = new HTMLRewriter()
      .on('#app', {
        element: el => {
          el.setAttribute('data-request', props)
        },
      })
      .transform(shell)
    page.headers.set('Cache-Control', 'no-store')
    page.headers.set('Referrer-Policy', 'no-referrer')
    page.headers.set(
      'Content-Security-Policy',
      "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    )
    return page
  },
}
