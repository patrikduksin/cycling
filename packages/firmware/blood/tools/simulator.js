import { expect, test as run } from 'bun:test'

export const test = run.skipIf(!process.env.BLOOD_SIM)

function parseSnapshots(output) {
  return output.trim().split('\n').map(line => JSON.parse(line))
}

export async function replay(trace, ...args) {
  const child = Bun.spawn([process.env.BLOOD_SIM, `scenarios/${trace}.trace`, ...args], {
    stdin: 'ignore', stdout: 'pipe', stderr: 'inherit',
  })
  const output = await new Response(child.stdout).text()
  expect(await child.exited).toBe(0)
  return parseSnapshots(output)
}

export function fromStdin(trace, ...args) {
  return Bun.spawnSync([process.env.BLOOD_SIM, '-', ...args], { stdin: Buffer.from(trace) })
}

export function snapshots(trace, ...args) {
  const result = fromStdin(trace, ...args)
  expect(result.stderr.toString()).toBe('')
  expect(result.exitCode).toBe(0)
  return parseSnapshots(result.stdout.toString())
}
