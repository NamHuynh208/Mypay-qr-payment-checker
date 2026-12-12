import { createHash } from 'crypto';
import { VCBBankService, crc16 } from './vcbbank.services';
import { GateConfig, GateType } from '../../gate.interface';
import { axios } from '../../../shards/helpers/axios';

jest.mock('../../../shards/helpers/axios', () => ({
  axios: {
    get: jest.fn(),
    post: jest.fn(),
  },
}));

describe('VCBBankService', () => {
  const config: GateConfig = {
    name: 'vcb_test',
    type: GateType.VCBBANK,
    password: 'test-password',
    account: '123456789',
    login_id: 'test-user',
    device_id: 'test-device',
    user_agent:
      'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.7727.56 Safari/537.36',
    repeat_interval_in_sec: 10,
    get_transaction_day_limit: 14,
    get_transaction_count_limit: 100,
  };

  const createService = () =>
    new VCBBankService(
      config,
      { emit: jest.fn() } as any,
      { solveCaptcha: jest.fn().mockResolvedValue('ABCDE') } as any,
      {
        getProxy: jest.fn().mockResolvedValue(null),
        getProxyAgent: jest.fn().mockResolvedValue(undefined),
      } as any,
    );

  beforeEach(() => {
    jest.clearAllMocks();
    (axios.get as jest.Mock).mockResolvedValue({
      data: Buffer.from('captcha'),
    });
  });

  it('stops when VCB reports an unverified browser', async () => {
    const service = createService();
    jest.spyOn(service as any, 'makeRequest').mockResolvedValue({
      code: '20231',
      des: 'trình duyệt chưa xác thực',
    });

    await expect((service as any).login()).rejects.toThrow(
      'VCB login failed (20231): trình duyệt chưa xác thực',
    );
  });

  it('stores the authenticated session after a successful login', async () => {
    const service = createService();
    const makeRequest = jest
      .spyOn(service as any, 'makeRequest')
      .mockResolvedValue({
        code: '00',
        des: 'Success',
        sessionId: 'session-id',
        userInfo: {
          cif: 'cif',
          mobileId: 'mobile-id',
          clientId: 'client-id',
        },
      });

    await (service as any).login();

    expect(axios.get).toHaveBeenCalledWith(
      expect.stringContaining('/utility-service/v2/captcha/MASS/'),
      expect.objectContaining({
        headers: expect.objectContaining({
          'User-Agent': config.user_agent,
        }),
      }),
    );
    expect(makeRequest).toHaveBeenCalledWith(
      '/authen-service/v1/login',
      expect.objectContaining({
        DT: 'WINDOWS_WEB',
        PM: 'Chrome',
        OV: '147.0.7727.56',
      }),
    );
    expect((service as any).sessionId).toBe('session-id');
    expect((service as any).cif).toBe('cif');
    expect((service as any).mobileId).toBe('mobile-id');
    expect((service as any).clientId).toBe('client-id');
  });

  const loginOk = {
    code: '00',
    sessionId: 'session-id',
    userInfo: { cif: 'cif', mobileId: 'm', clientId: 'c' },
  };
  const tx = (ref: string, cd = '+') => ({
    Reference: ref,
    CD: cd,
    Amount: '1,000',
    Description: 'PAY' + ref,
    PostingDate: '2026-12-12',
    PostingTime: '101112',
  });

  it('computes CRC-16/ARC', () => {
    expect(crc16('123456789')).toBe(0xbb3d);
  });

  it('signs headers like VCB web: "undefined" before login, login_id after', () => {
    const service = createService();
    const sha = (s: string) => createHash('sha256').update(s).digest('hex');

    const before = (service as any).buildHeaders();
    expect(before['X-Lim-ID']).toBe(sha('undefined6q93-@u9'));
    expect(before['X-Request-ID']).toMatch(
      new RegExp(crc16('undefined').toString(16) + '$'),
    );

    (service as any).sessionId = 'session-id';
    const after = (service as any).buildHeaders();
    expect(after['X-Lim-ID']).toBe(sha('test-user6q93-@u9'));
  });

  it('retries a wrong captcha at most 3 times', async () => {
    const service = createService();
    const makeRequest = jest
      .spyOn(service as any, 'makeRequest')
      .mockResolvedValue({ code: '0111', des: 'captcha sai' });
    jest.spyOn(global, 'setTimeout').mockImplementation(((fn: any) => {
      fn();
      return 0;
    }) as any);

    await expect((service as any).login()).rejects.toThrow('(0111)');
    expect(makeRequest).toHaveBeenCalledTimes(3);
    (global.setTimeout as unknown as jest.SpyInstance).mockRestore();
  });

  it('logs in after one wrong captcha', async () => {
    const service = createService();
    jest
      .spyOn(service as any, 'makeRequest')
      .mockResolvedValueOnce({ code: '0111' })
      .mockResolvedValueOnce(loginOk);
    jest.spyOn(global, 'setTimeout').mockImplementation(((fn: any) => {
      fn();
      return 0;
    }) as any);

    await (service as any).login();
    expect((service as any).sessionId).toBe('session-id');
    (global.setTimeout as unknown as jest.SpyInstance).mockRestore();
  });

  it('reads every page, keeps incoming only, drops duplicates', async () => {
    const service = createService();
    (service as any).sessionId = 'session-id';
    const makeRequest = jest
      .spyOn(service as any, 'makeRequest')
      .mockResolvedValueOnce({
        code: '00',
        nextIndex: '1',
        transactions: [tx('A'), tx('B', '-')],
      })
      .mockResolvedValueOnce({
        code: '00',
        nextIndex: '0',
        transactions: [tx('A'), tx('C')],
      });

    const payments = await service.getHistory();

    expect(makeRequest).toHaveBeenCalledTimes(2);
    expect(makeRequest.mock.calls[1][1]).toMatchObject({ pageIndex: 1 });
    expect(payments.map((p) => p.transaction_id)).toEqual([
      'vcbbank-A',
      'vcbbank-C',
    ]);
    expect(payments[0].amount).toBe(1000);
  });

  it('re-logs in once when the session expired', async () => {
    const service = createService();
    (service as any).sessionId = 'old';
    jest
      .spyOn(service as any, 'makeRequest')
      .mockResolvedValueOnce({ code: '108' })
      .mockResolvedValueOnce(loginOk)
      .mockResolvedValueOnce({
        code: '00',
        nextIndex: '0',
        transactions: [tx('A')],
      });

    const payments = await service.getHistory();
    expect(payments).toHaveLength(1);
    expect((service as any).sessionId).toBe('session-id');
  });

  describe('with VCB_SIDECAR_URL', () => {
    beforeEach(() => {
      process.env.VCB_SIDECAR_URL = 'http://sidecar:8000/';
    });
    afterEach(() => {
      delete process.env.VCB_SIDECAR_URL;
    });

    it('solves captcha and relays requests through the sidecar', async () => {
      const service = createService();
      (axios.get as jest.Mock).mockResolvedValue({ data: 'OK|12345' });
      (axios.post as jest.Mock).mockResolvedValue({ data: { d: 'x', k: 'y' } });
      jest
        .spyOn((service as any).encrypt, 'decryptResponse')
        .mockReturnValue(JSON.stringify(loginOk));

      await (service as any).login();

      expect((axios.get as jest.Mock).mock.calls[0][0]).toMatch(
        /^http:\/\/sidecar:8000\/captcha\/[0-9a-f-]{36}$/,
      );
      const [url, body] = (axios.post as jest.Mock).mock.calls[0];
      expect(url).toBe('http://sidecar:8000/relay');
      expect(body.path).toBe('/authen-service/v1/login');
      expect(body.headers['X-Lim-ID']).toBeDefined();
      expect(body.json).toHaveProperty('d');
      expect((service as any).sessionId).toBe('session-id');
    });

    it('fails on a sidecar captcha error', async () => {
      const service = createService();
      (axios.get as jest.Mock).mockResolvedValue({
        data: 'ERROR|upstream 500',
      });
      await expect((service as any).solveCaptcha('abc')).rejects.toThrow(
        'Captcha error ERROR|upstream 500',
      );
    });
  });
});
