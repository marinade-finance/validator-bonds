import {
  browserCommand,
  isTelegramLink,
} from '../src/commands/manage/subscribe'

describe('isTelegramLink', () => {
  it('accepts an https://t.me link', () => {
    expect(isTelegramLink('https://t.me/bot?start=abc')).toBe(true)
  })

  it.each([
    'http://t.me/x',
    'https://t.me.evil.example/x',
    'https://evil.example/https://t.me/',
    'https://user@t.me/x',
    'https://t.me/x\n$(id)',
    'https://t.me/x $(id)',
    'javascript:alert(1)',
    '',
  ])('rejects %j', link => {
    expect(isTelegramLink(link)).toBe(false)
  })
})

describe('browserCommand', () => {
  const url = 'https://t.me/bot?start=a&b=$(id)'

  it.each(['linux', 'darwin', 'win32'] as NodeJS.Platform[])(
    'passes the URL as one argument on %s',
    platform => {
      const [, args] = browserCommand(platform, url)
      expect(args[args.length - 1]).toBe(url)
      expect(args.filter(arg => arg.includes('t.me'))).toEqual([url])
    },
  )
})
