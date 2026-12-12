import { WebhookService } from './webhook.service';

jest.mock('bullmq', () => ({
  Queue: jest.fn(),
  Worker: jest.fn(() => ({ on: jest.fn() })),
}));

describe('WebhookService admin editing', () => {
  let stored: Record<string, any>;
  const paymentConfigService = {
    getConfigPath: jest.fn(async () =>
      Object.entries(stored).map(([name, value]) => ({ name, ...value })),
    ),
    setWebhook: jest.fn(async (name: string, value: any) => {
      if (value) stored[name] = value;
      else delete stored[name];
    }),
  };
  let service: WebhookService;

  beforeEach(async () => {
    stored = {
      shop: {
        url: 'https://shop.example/hook',
        token: 'old-token',
        conditions: { content_regex: '.*', account_regex: '.*' },
      },
    };
    service = new WebhookService(
      { get: jest.fn() } as any,
      paymentConfigService as any,
    );
    await service.reload();
  });

  it('keeps the stored token when editing with a blank token', async () => {
    await service.save(
      { name: 'shop', url: 'https://shop.example/new', token: '' },
      'shop',
    );
    expect(stored.shop).toEqual({
      url: 'https://shop.example/new',
      token: 'old-token',
      conditions: { content_regex: '.*', account_regex: '.*' },
    });
  });

  it('never returns the token', () => {
    expect(JSON.stringify(service.list())).not.toContain('old-token');
  });

  it.each([
    [{ name: 'ab', url: 'https://x.example', token: 't' }, 'Tên webhook'],
    [{ name: 'new_hook', url: 'ftp://x', token: 't' }, 'URL'],
    [{ name: 'new_hook', url: 'https://x.example', token: '' }, 'token'],
    [
      {
        name: 'new_hook',
        url: 'https://x.example',
        token: 't',
        contentRegex: '(',
      },
      'Regex',
    ],
    [{ name: 'shop', url: 'https://x.example', token: 't' }, 'đã tồn tại'],
  ])('rejects invalid input %#', async (input, message) => {
    await expect(service.save(input)).rejects.toThrow(message);
  });

  it('removes a webhook', async () => {
    await service.remove('shop');
    expect(stored).toEqual({});
    expect(service.list()).toEqual([]);
  });

  it('finds a webhook by its exact token only', () => {
    expect(service.findByToken('old-token')?.name).toBe('shop');
    expect(service.findByToken('old-toke')).toBeUndefined();
    expect(service.findByToken('')).toBeUndefined();
    expect(service.findByToken(undefined)).toBeUndefined();
  });
});
