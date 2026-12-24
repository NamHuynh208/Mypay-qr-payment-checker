import * as crypto from 'crypto';
import * as moment from 'moment-timezone';
import { axios } from 'src/shards/helpers/axios';
import { GateType, Payment } from '../gate.interface';
import { InteractiveGate } from '../interactive.gate';

const API_URL = 'https://api-ipay.vietinbank.vn';
// Public key shipped in the iPay web client.
const PUBLIC_KEY = `-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDLenQHmHpaqYX4IrRVM8H1uB21
xWuY+clsvn79pMUYR2KwIEfeHcnZFFshjDs3D2ae4KprjkOFZPYzEWzakg2nOIUV
WO+Q6RlAU1+1fxgTvEXi4z7yi+n0Zs0puOycrm8i67jsQfHi+HgdMxCaKzHvbECr
+JWnLxnEl6615hEeMQIDAQAB
-----END PUBLIC KEY-----`;
const RSA_CHUNK = 128 - 42; // 1024-bit OAEP-SHA1

const HEADERS = {
  Accept: 'application/json',
  'User-Agent':
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36',
  Origin: 'https://ipay.vietinbank.vn',
  Referer: 'https://ipay.vietinbank.vn/',
};

const LOGIN_ERRORS = {
  LOGON_CREDENTIALS_REJECTED: 'sai tên đăng nhập hoặc mật khẩu',
  LOGON_ATTEMPTS_EXCEEDED: 'quá số lần đăng nhập, kiểm tra trong app iPay',
};

type IPayTransaction = {
  trxId?: string;
  dorC?: string;
  amount?: string | number;
  currency?: string;
  remark?: string;
  processDate?: string;
};

export function signPayload(data: Record<string, string>): string {
  const encode = (value: string) =>
    encodeURIComponent(value).replace(
      /[!'()*]/g,
      (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase(),
    );
  const query = Object.keys(data)
    .sort((a, b) => a.localeCompare(b))
    .map((key) => `${encode(key)}=${encode(data[key])}`)
    .join('&');
  return crypto.createHash('md5').update(query).digest('hex');
}

export function encryptPayload(data: unknown, key = PUBLIC_KEY): string {
  const bytes = Buffer.from(JSON.stringify(data));
  // iPay splits into equal chunks, not into full chunks plus a remainder.
  const size = Math.ceil(bytes.length / Math.ceil(bytes.length / RSA_CHUNK));
  const parts: Buffer[] = [];
  for (let i = 0; i < bytes.length; i += size) {
    parts.push(
      crypto.publicEncrypt(
        { key, padding: crypto.constants.RSA_PKCS1_OAEP_PADDING },
        bytes.subarray(i, i + size),
      ),
    );
  }
  return Buffer.concat(parts).toString('base64');
}

export class VietinBankService extends InteractiveGate {
  private sessionId?: string;

  hasSession() {
    return Boolean(this.sessionId);
  }

  protected async login() {
    for (let attempt = 0; attempt < 3; attempt++) {
      const captchaId = Array.from(
        { length: 9 },
        () => 'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789'[crypto.randomInt(36)],
      ).join('');
      const { data: svg } = await axios.get(
        `${API_URL}/api/get-captcha/${captchaId}`,
        {
          headers: HEADERS,
          responseType: 'text',
          httpsAgent: await this.getProxyAgent(),
          proxy: false,
        },
      );
      const captchaCode = await this.ask(
        'captcha',
        'Nhập 6 số trong ảnh để đăng nhập VietinBank iPay',
        'data:image/svg+xml;base64,' + Buffer.from(svg).toString('base64'),
      );

      const result = await this.post('/ipay/wa/signIn', {
        userName: this.config.login_id,
        accessCode: this.config.password,
        captchaCode,
        captchaId,
        browserInfo: 'Chrome-147',
        clientInfo: '127.0.0.1;Windows',
        deviceIdentity: crypto
          .createHash('sha256')
          .update('mypay:' + this.config.login_id)
          .digest('hex'),
        screenResolution: '1440x900',
      });
      if (result.error === false && result.sessionId) {
        this.sessionId = String(result.sessionId);
        await this.checkAccount();
        return;
      }
      if (!/CAPTCHA/.test(String(result.errorCode))) {
        throw new Error(
          `VietinBank từ chối đăng nhập: ${
            LOGIN_ERRORS[result.errorCode] ||
            result.errorMessage ||
            result.errorCode
          }`,
        );
      }
    }
    throw new Error('Nhập sai captcha VietinBank 3 lần, hãy kết nối lại');
  }

  /** iPay's web client loads the accounts before any history request. */
  private async checkAccount() {
    const { accounts } = await this.post('/ipay/wa/getEntitiesAndAccounts', {});
    if (
      !Array.isArray(accounts) ||
      !accounts.some((item) => String(item.number) === this.config.account)
    ) {
      this.sessionId = undefined;
      throw new Error('Không thấy số tài khoản này trong VietinBank iPay');
    }
  }

  private async post(path: string, values: Record<string, string>) {
    const payload: Record<string, string> = {
      ...values,
      lang: 'vi',
      channel: 'IB',
      requestId: `${crypto
        .randomBytes(6)
        .toString('hex')
        .toUpperCase()}|${Date.now()}`,
    };
    if (this.sessionId) payload.sessionId = this.sessionId;
    payload.signature = signPayload(payload);
    const { data, status } = await axios.post(
      API_URL + path,
      { encrypted: encryptPayload(payload) },
      {
        headers: HEADERS,
        httpsAgent: await this.getProxyAgent(),
        proxy: false,
        // iPay reports business errors in the body of 4xx replies.
        validateStatus: (code) => code < 500 && code !== 429,
      },
    );
    if (!data || typeof data !== 'object') {
      throw new Error(`VietinBank trả về dữ liệu lạ (HTTP ${status})`);
    }
    return data;
  }

  async getHistory(): Promise<Payment[]> {
    this.requireSession();
    const now = moment().tz('Asia/Ho_Chi_Minh');
    const result = await this.post('/ipay/wa/getHistTransactions', {
      accountNumber: this.config.account,
      startDate: now
        .clone()
        .subtract(this.config.get_transaction_day_limit, 'days')
        .format('YYYY-MM-DD'),
      endDate: now.format('YYYY-MM-DD'),
      maxResult: String(this.config.get_transaction_count_limit),
      pageNumber: '0',
      searchFromAmt: '',
      searchToAmt: '',
      searchKey: '',
      tranType: '',
    });
    if (result.error !== false || !Array.isArray(result.transactions)) {
      this.sessionId = undefined;
      throw new Error(
        `Phiên VietinBank đã hết (${
          result.errorCode || 'không rõ mã lỗi'
        }), bấm "Kết nối" để đăng nhập lại`,
      );
    }
    return this.mapTransactions(result.transactions);
  }

  mapTransactions(transactions: IPayTransaction[]): Payment[] {
    return transactions.flatMap((item) => {
      const amount = Number(String(item.amount).replace(/,/g, ''));
      const date = moment.tz(
        String(item.processDate).trim(),
        ['DD-MM-YYYY HH:mm:ss', 'DD/MM/YYYY HH:mm:ss', moment.ISO_8601],
        true,
        'Asia/Ho_Chi_Minh',
      );
      if (
        String(item.dorC).toUpperCase() !== 'C' ||
        item.currency !== 'VND' ||
        !item.trxId ||
        !(amount > 0) ||
        !date.isValid()
      ) {
        return [];
      }
      return {
        transaction_id: 'vietinbank-' + item.trxId,
        amount,
        content: item.remark || '',
        date: date.toDate(),
        account_receiver: this.config.account,
        gate: GateType.VIETINBANK,
      };
    });
  }
}
