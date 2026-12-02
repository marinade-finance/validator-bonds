import { execFileSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const SCRIPTS_DIR = join(__dirname, '..', '..', '..', 'scripts')

describe('gh_curl.bash', () => {
  let tmpDir: string
  let env: NodeJS.ProcessEnv

  beforeEach(() => {
    tmpDir = mkdtempSync(join(tmpdir(), 'gh-curl-'))
    const stub = join(tmpDir, 'curl')
    writeFileSync(stub, '#!/bin/bash\nprintf "%s\\n" "$@"\n')
    chmodSync(stub, 0o755)
    env = { PATH: `${tmpDir}:${process.env.PATH ?? ''}` }
  })

  afterEach(() => {
    rmSync(tmpDir, { recursive: true, force: true })
  })

  function curlArgs(endpoint: string, extraEnv: NodeJS.ProcessEnv = {}) {
    return execFileSync('bash', [join(SCRIPTS_DIR, 'gh_curl.bash'), endpoint], {
      env: { ...env, ...extraEnv },
      encoding: 'utf-8',
    })
      .trimEnd()
      .split('\n')
  }

  it('passes the endpoint as one literal argument', () => {
    const marker = join(tmpDir, 'marker')
    const endpoint = `https://api.github.com/x/$(touch ${marker});echo`

    const args = curlArgs(endpoint)

    expect(args[args.length - 1]).toEqual(endpoint)
    expect(existsSync(marker)).toBe(false)
  })

  it('sends the bearer token when set', () => {
    expect(
      curlArgs('https://api.github.com/x', { GH_BEARER_TOKEN: 't0ken' }),
    ).toContain('Authorization: Bearer t0ken')
    expect(curlArgs('https://api.github.com/x').join('\n')).not.toContain(
      'Authorization',
    )
  })
})
