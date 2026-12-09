import { fetchBiddingFundable } from '../src/run-auction'

describe('fetchBiddingFundable', () => {
  const originalFetch = global.fetch

  afterEach(() => {
    global.fetch = originalFetch
  })

  it('maps fundable_amount by vote account, null and a missing key to null', async () => {
    const fetchMock = jest.fn((_url: string) =>
      Promise.resolve({
        ok: true,
        status: 200,
        json: () =>
          Promise.resolve({
            bonds: [
              { vote_account: 'number', fundable_amount: 2_000_000_000.9 },
              { vote_account: 'zero', fundable_amount: 0 },
              { vote_account: 'null', fundable_amount: null },
              { vote_account: 'missing' },
            ],
          }),
      } as Response),
    )
    global.fetch = fetchMock as unknown as typeof fetch

    const fundable = await fetchBiddingFundable('https://bonds.test')

    expect(fetchMock.mock.calls[0]![0]).toBe('https://bonds.test/bonds/bidding')
    expect([...fundable]).toEqual([
      ['number', 2_000_000_000n],
      ['zero', 0n],
      ['null', null],
      ['missing', null],
    ])
  })

  it('fails the run when the bonds API fails', async () => {
    global.fetch = jest.fn(() =>
      Promise.resolve({ ok: false, status: 503 } as Response),
    ) as unknown as typeof fetch

    await expect(fetchBiddingFundable('https://bonds.test')).rejects.toThrow(
      'HTTP 503',
    )
  })
})
