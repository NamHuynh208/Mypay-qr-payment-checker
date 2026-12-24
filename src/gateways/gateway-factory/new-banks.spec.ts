import * as crypto from 'crypto';
import { axios } from 'src/shards/helpers/axios';
import { GateConfig, GateType } from '../gate.interface';
import { BidvService, decryptBody, encryptBody } from './bidv.services';
import { OcbService, parseLoginForm } from './ocb.services';
import { TimoService } from './timo.services';
import { VietinBankService, encryptPayload } from './vietinbank.services';
import { VPBankService } from './vpbank.services';

jest.mock('src/shards/helpers/axios', () => ({
  axios: { get: jest.fn(), post: jest.fn(), request: jest.fn() },
}));
const http = axios as jest.Mocked<typeof axios>;

const config = (type: GateType): GateConfig => ({
  name: 'bank_1',
  type,
  login_id: '0900000000',
  password: 'test-password',
  account: '123456789',
  repeat_interval_in_sec: 10,
  get_transaction_day_limit: 14,
  get_transaction_count_limit: 100,
});
const create = <T>(Service: new (...args: any[]) => T, type: GateType): T =>
  new Service(
    config(type),
    { emit: jest.fn() },
    {},
    { getProxyAgent: jest.fn() },
  );
const flush = () => new Promise((resolve) => setImmediate(resolve));

beforeEach(() => jest.resetAllMocks());

describe('VPBankService', () => {
  const service = create(VPBankService, GateType.VPBANK);
  const feed = (...items: string[]) => JSON.stringify({ group: items });

  it('keeps only explicit incoming VND for this account', () => {
    const payments = service.parseFeed(
      feed(
        'VPB:26/01/2026 23:11|123456789|+1,500,000VND|2,000,000VND|MYPAY 1',
        'VPB:26/01/2026 23:12|123456789|-5,000VND|1VND|out',
        'VPB:26/01/2026 23:13|123456789|5,000VND|1VND|no sign',
        'VPB:26/01/2026 23:14|123456789|+5USD|1USD|foreign',
        'VPB:26/01/2026 23:15|999999999|+5,000VND|1VND|other account',
        'broken',
      ),
    );
    expect(payments).toHaveLength(1);
    expect(payments[0]).toMatchObject({
      amount: 1500000,
      content: 'MYPAY 1',
      date: new Date('2026-01-26T23:11:00+07:00'),
    });
    expect(service.parseFeed(null)).toEqual([]);
  });

  it('renews an expired share token only once', async () => {
    http.get.mockImplementation(async (url) => {
      if (url.includes('/Validation'))
        return { data: { d: { Status: '1', Jwt: 'jwt' } } };
      throw new Error('expired');
    });
    const gate = create(VPBankService, GateType.VPBANK);
    await gate.warmUp();
    await expect(gate.getHistory()).rejects.toThrow('expired');
    expect(http.get).toHaveBeenCalledTimes(4);
  });
});

describe('VietinBankService', () => {
  it('encrypts long payloads in chunks the bank key can open', () => {
    const { publicKey, privateKey } = crypto.generateKeyPairSync('rsa', {
      modulusLength: 1024,
      publicKeyEncoding: { type: 'spki', format: 'pem' },
      privateKeyEncoding: { type: 'pkcs8', format: 'pem' },
    });
    const data = { text: 'x'.repeat(500) };
    const bytes = Buffer.from(encryptPayload(data, publicKey), 'base64');
    const parts = [];
    for (let i = 0; i < bytes.length; i += 128)
      parts.push(crypto.privateDecrypt(privateKey, bytes.subarray(i, i + 128)));
    expect(JSON.parse(Buffer.concat(parts).toString())).toEqual(data);
  });

  it('logs in with the typed captcha and drops an expired session', async () => {
    const gate = create(VietinBankService, GateType.VIETINBANK);
    await expect(gate.getHistory()).rejects.toThrow('Kết nối');
    expect(http.post).not.toHaveBeenCalled();

    http.get.mockResolvedValue({ data: '<svg/>' });
    http.post
      .mockResolvedValueOnce({
        data: { error: true, errorCode: 'INVALID_CAPTCHA' },
      })
      .mockResolvedValueOnce({ data: { error: false, sessionId: 's' } })
      .mockResolvedValueOnce({ data: { accounts: [{ number: '123456789' }] } })
      .mockResolvedValueOnce({
        data: { error: true, errorCode: 'SESSION_EXPIRED' },
      });
    const login = gate.connect();
    for (let i = 0; i < 2; i++) {
      await flush();
      const { challenge } = gate.getLoginState();
      expect(challenge.kind).toBe('captcha');
      expect(gate.answerChallenge('stale', '1')).toBe(false);
      expect(gate.answerChallenge(challenge.id, '123456')).toBe(true);
    }
    await login;
    expect(gate.hasSession()).toBe(true);

    await expect(gate.getHistory()).rejects.toThrow('SESSION_EXPIRED');
    expect(gate.hasSession()).toBe(false);
  });

  it('maps only VND credits', () => {
    const row = {
      trxId: '1',
      dorC: 'C',
      amount: '10,000',
      currency: 'VND',
      remark: 'MYPAY 1',
      processDate: '24-12-2026 10:20:30',
    };
    const payments = create(
      VietinBankService,
      GateType.VIETINBANK,
    ).mapTransactions([
      row,
      { ...row, dorC: 'D' },
      { ...row, currency: 'USD' },
      { ...row, processDate: undefined },
    ]);
    expect(payments).toHaveLength(1);
    expect(payments[0]).toMatchObject({
      amount: 10000,
      date: new Date('2026-12-24T10:20:30+07:00'),
    });
  });
});

describe('BidvService', () => {
  it('round-trips the encrypted body', () => {
    const { publicKey, privateKey } = crypto.generateKeyPairSync('rsa', {
      modulusLength: 1024,
      publicKeyEncoding: { type: 'spki', format: 'pem' },
      privateKeyEncoding: { type: 'pkcs1', format: 'pem' },
    });
    expect(decryptBody(encryptBody('Tiếng Việt', publicKey), privateKey)).toBe(
      'Tiếng Việt',
    );
  });

  it('maps only VND credits', () => {
    const row = {
      refNo: '1',
      txnType: '+',
      amount: '10000',
      ccy: 'VND',
      txnDate: '24/12/2026',
      txnTime: '10:20:30',
      txnRemark: 'MYPAY 1',
    };
    const payments = create(BidvService, GateType.BIDV).mapTransactions([
      row,
      { ...row, txnType: '-' },
      { ...row, txnTime: undefined },
    ]);
    expect(payments).toHaveLength(1);
    expect(payments[0].date).toEqual(new Date('2026-12-24T10:20:30+07:00'));
  });
});

describe('OcbService', () => {
  const page = (inputs: string) =>
    `<form action="/auth/step?a=1&amp;b=2" method="post">${inputs}</form>`;
  const reply = (data: string, headers = {}) =>
    ({ status: 200, data, headers }) as any;

  it('reads a Keycloak form', () => {
    expect(
      parseLoginForm(
        page(
          '<input type="hidden" name="x" value="a&amp;b"><input type="submit" name="go">',
        ),
        'https://identity-omni.ocb.com.vn/auth/x',
      ),
    ).toEqual({
      url: 'https://identity-omni.ocb.com.vn/auth/step?a=1&b=2',
      fields: { x: 'a&b' },
    });
  });

  it('signs in with password and OTP, sending cookies back', async () => {
    let state: string;
    http.request.mockImplementation(async ({ url, data, headers }: any) => {
      if (url.includes('/auth?')) {
        state = new URL(url).searchParams.get('state');
        return reply(
          page(
            '<input name="username"><input name="password" type="password">',
          ),
          { 'set-cookie': ['SID=abc; Path=/; HttpOnly'] },
        );
      }
      expect(headers.Cookie).toBe('SID=abc');
      if (url.endsWith('/token'))
        return reply('{"access_token":"t","refresh_token":"r"}');
      if (data.includes('password=')) return reply(page('<input name="otp">'));
      expect(data).toContain('otp=654321');
      return reply('', {
        location: `https://ocbomni.ocb.com.vn/select-context?state=${state}&code=c`,
      });
    });
    const gate = create(OcbService, GateType.OCB);
    const login = gate.connect();
    await flush();
    const { challenge } = gate.getLoginState();
    expect(challenge.kind).toBe('otp');
    gate.answerChallenge(challenge.id, '654321');
    await login;
    expect(gate.hasSession()).toBe(true);
  });

  it('sends the password once and never to another host', async () => {
    http.request.mockResolvedValue(
      reply(page('<input name="password" type="password">')),
    );
    await expect(create(OcbService, GateType.OCB).connect()).rejects.toThrow(
      'sai tên đăng nhập',
    );
    expect(http.request).toHaveBeenCalledTimes(2);

    http.request.mockClear();
    http.request.mockResolvedValue(
      reply(
        '<form action="https://evil.example/"><input name="password"></form>',
      ),
    );
    await expect(create(OcbService, GateType.OCB).connect()).rejects.toThrow(
      'địa chỉ lạ',
    );
    expect(http.request).toHaveBeenCalledTimes(1);
  });
});

describe('TimoService', () => {
  it('asks for the device OTP, then re-logs in only once on 401', async () => {
    const ok = { code: 200, data: { token: 't', timoDeviceId: 'd' } };
    http.post
      .mockResolvedValueOnce({
        data: { code: 6001, data: { refNo: 'r', token: 'x' } },
      })
      .mockResolvedValueOnce({ data: ok })
      .mockResolvedValueOnce({ data: { code: 401 } })
      .mockResolvedValueOnce({ data: ok })
      .mockResolvedValueOnce({ data: { code: 401 } });
    const gate = create(TimoService, GateType.TIMO);
    const login = gate.connect();
    await flush();
    gate.answerChallenge(gate.getLoginState().challenge.id, '123456');
    await login;
    await expect(gate.getHistory()).rejects.toThrow('lịch sử Timo');
    expect(http.post).toHaveBeenCalledTimes(5);
    expect(gate.hasSession()).toBe(false);
  });

  it('maps only incoming money', () => {
    const row = {
      refNo: '1',
      txnAmount: 10000,
      txnDesc: 'MYPAY 1',
      transactionTime: '24/12/2026 10:20:30 +0700',
    };
    const payments = create(TimoService, GateType.TIMO).mapTransactions([
      row,
      { ...row, txnAmount: -10000 },
    ]);
    expect(payments).toHaveLength(1);
    expect(payments[0].date).toEqual(new Date('2026-12-24T10:20:30+07:00'));
  });
});
