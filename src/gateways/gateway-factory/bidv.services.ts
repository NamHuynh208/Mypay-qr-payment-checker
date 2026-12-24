import * as crypto from 'crypto';
import * as fs from 'fs';
import * as moment from 'moment-timezone';
import * as forge from 'node-forge';
import * as path from 'path';
import { axios } from 'src/shards/helpers/axios';
import { GateType, Payment } from '../gate.interface';
import { InteractiveGate } from '../interactive.gate';

const API_URL = 'https://omnigateway.bidv.com.vn/';
const WEB_ORIGIN = 'https://smartbanking.bidv.com.vn';
// Public key shipped in the SmartBanking web client.
const SERVER_KEY = `-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAy6bC9ub46VDwZL5rwtbW
2vBlHsqGzn6kr8OX7dKn+jHZxJxHSOGwTlqi+/QsSZ8wbUDkyK66atYB4Y06j1HS
RimLG2zKK6BwqtMwM1VBwepy6nB+JsbobmvDInU/8cArdQRVNwWMHWwV0ZB0a3wp
FCvVSwF61zFh5aG1Gbfvkbwdh4bpRa860MTyK19+rRXboROQmQYXfLWbrsI7vc3Q
FRfgHIdh3baVd0mjmgMhE9yXwzroOxd418aWUQ9eSY1xmEmX9QynG9dYBMl/zzuS
mM6CfJwKdsswKF0vmhRSLOBv+j/jABADcnrcIhcBS3EnTtSXDQPn/O/osqvRu5q
xvQIDAQAB
-----END PUBLIC KEY-----`;

const ENDPOINTS = {
  login: { path: 'authensrv/auth/login', mid: 1, functionId: '1' },
  approval: {
    path: 'authensrv/auth/result-cross-login',
    mid: 30,
    functionId: '1',
  },
  history: {
    path: 'transferinsrv/accounts/history',
    mid: 12,
    functionId: '6',
  },
};
const HEADERS = {
  Accept: 'application/json',
  'Accept-Language': 'vi',
  'User-Agent':
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36',
  Origin: WEB_ORIGIN,
  Referer: WEB_ORIGIN + '/',
};
const MAX_PAGES = 10;

type BidvTransaction = {
  refNo?: string;
  txnType?: string;
  amount?: string | number;
  ccy?: string;
  txnDate?: string;
  txnTime?: string;
  txnRemark?: string;
  balance?: string;
  postingDate?: string;
  postingOrder?: string;
};

type Device = { browserId: string; clientId: string };

/** AES-256-CTR body; the base64 AES key travels RSA PKCS#1 v1.5 encrypted. */
export function encryptBody(text: string, publicKeyPem = SERVER_KEY) {
  const key = crypto.randomBytes(32);
  const iv = crypto.randomBytes(16);
  const cipher = crypto.createCipheriv('aes-256-ctr', key, iv);
  return {
    d: Buffer.concat([
      iv,
      cipher.update(text, 'utf8'),
      cipher.final(),
    ]).toString('base64'),
    k: crypto
      .publicEncrypt(
        { key: publicKeyPem, padding: crypto.constants.RSA_PKCS1_PADDING },
        Buffer.from(key.toString('base64')),
      )
      .toString('base64'),
  };
}

export function decryptBody(
  body: { d: string; k: string },
  privateKeyPem: string,
) {
  // forge, because patched Node 20 refuses PKCS#1 v1.5 private decryption.
  const key = forge.pki
    .privateKeyFromPem(privateKeyPem)
    .decrypt(forge.util.decode64(body.k));
  const data = Buffer.from(body.d, 'base64');
  const decipher = crypto.createDecipheriv(
    'aes-256-ctr',
    Buffer.from(key, 'base64'),
    data.subarray(0, 16),
  );
  return Buffer.concat([
    decipher.update(data.subarray(16)),
    decipher.final(),
  ]).toString('utf8');
}

export class BidvService extends InteractiveGate {
  private accessKey = '';
  private loggedIn = false;
  private device: Device = { browserId: '', clientId: '' };
  private keys?: { publicKey: string; privateKey: string };

  hasSession() {
    return this.loggedIn;
  }

  protected async login() {
    const user = this.config.login_id.trim();
    if (!/^\d{9,12}$/.test(user)) {
      throw new Error('Tên đăng nhập BIDV phải là số điện thoại');
    }
    const pair = crypto.generateKeyPairSync('rsa', {
      modulusLength: 1024,
      publicKeyEncoding: { type: 'spki', format: 'pem' },
      privateKeyEncoding: { type: 'pkcs1', format: 'pem' },
    });
    this.keys = {
      publicKey: pair.publicKey.replace(/-----[^-]+-----|\s/g, ''),
      privateKey: pair.privateKey,
    };
    this.accessKey = '';
    this.device = await this.loadDevice(user);

    const captchaToken = crypto.randomUUID();
    const { data: image, headers } = await axios.get(
      `${API_URL}authensrv/captcha/${captchaToken}`,
      {
        // With "Accept: application/json" BIDV answers an error instead.
        headers: { ...HEADERS, Accept: 'image/*' },
        responseType: 'arraybuffer',
        httpsAgent: await this.getProxyAgent(),
        proxy: false,
      },
    );
    if (!String(headers['content-type']).startsWith('image/')) {
      throw new Error('BIDV không trả về ảnh captcha, hãy thử lại sau');
    }
    const captchaValue = await this.ask(
      'captcha',
      'Nhập mã trong ảnh để đăng nhập BIDV SmartBanking',
      'data:image/jpeg;base64,' + Buffer.from(image).toString('base64'),
    );

    let result = await this.call(ENDPOINTS.login, {
      user,
      pin: this.config.password,
      captchaToken,
      captchaValue,
    });
    this.assertSuccess(result, 'BIDV từ chối đăng nhập');

    const loginType = String(result.loginType);
    if (loginType === '8' || loginType === '15') {
      const token = result.token;
      if (!this.device.browserId) {
        this.device.browserId = crypto.randomBytes(5).toString('hex') + user;
      }
      await this.waitForApproval(
        'Mở app BIDV SmartBanking và xác nhận đăng nhập, sau đó không mở lại app',
        async () => {
          result = await this.call(ENDPOINTS.approval, { user, token });
          if (String(result.code) === '88') return false;
          this.assertSuccess(result, 'BIDV từ chối đăng nhập');
          return true;
        },
      );
    } else if (loginType !== '1') {
      throw new Error(`BIDV yêu cầu kiểu đăng nhập chưa hỗ trợ: ${loginType}`);
    }

    if (!this.accessKey) throw new Error('BIDV không trả về phiên đăng nhập');
    if (result.clientId) this.device.clientId = String(result.clientId);
    await this.saveDevice();
    this.loggedIn = true;
  }

  /** The approved browser identity: keeping it makes later logins captcha-only. */
  private getDevicePath() {
    return path.join(
      process.cwd(),
      '.browser-data',
      `bidv-${path.basename(this.config.name)}.json`,
    );
  }

  private async loadDevice(user: string): Promise<Device> {
    try {
      const saved = JSON.parse(
        await fs.promises.readFile(this.getDevicePath(), 'utf8'),
      );
      if (saved.browserId?.endsWith(user)) return saved;
    } catch {
      // No usable saved device: BIDV will ask for approval in the app.
    }
    return { browserId: '', clientId: '' };
  }

  private async saveDevice() {
    const file = this.getDevicePath();
    await fs.promises.mkdir(path.dirname(file), { recursive: true });
    await fs.promises.writeFile(file, JSON.stringify(this.device), {
      mode: 0o600,
    });
  }

  private assertSuccess(result: any, prefix: string) {
    if (String(result.code) !== '00') {
      throw new Error(`${prefix}: ${result.des || `mã ${result.code}`}`);
    }
  }

  private async call(
    endpoint: { path: string; mid: number; functionId: string },
    fields: Record<string, unknown>,
  ) {
    const payload = {
      clientPubKey: this.keys.publicKey,
      ...fields,
      mid: endpoint.mid,
      DT: 'WINDOWS_WEB',
      PM: 'Chrome',
      OV: '156.0.8078.129',
      appVersion: '3.15.12.75',
      E: this.device.browserId,
      clientId: this.device.clientId,
      lang: 'vi',
      user: this.config.login_id.trim(),
      function: endpoint.functionId,
    };
    const { data, headers, status } = await axios.post(
      API_URL + endpoint.path,
      { ...encryptBody(JSON.stringify(payload)), mid: endpoint.mid },
      {
        headers: {
          ...HEADERS,
          Authorization: this.accessKey,
          'X-channel': 'IB',
          'X-Request-ID':
            Date.now() + String(crypto.randomInt(10 ** 10)).padStart(10, '0'),
        },
        httpsAgent: await this.getProxyAgent(),
        proxy: false,
        // BIDV sends encrypted error bodies with non-2xx statuses.
        validateStatus: () => true,
      },
    );
    // Every reply renews the token, sometimes with "Bearer" repeated.
    const token = headers.authorization;
    if (token) this.accessKey = token.replace(/^Bearer\s+(?=Bearer)/i, '');

    if (typeof data?.d === 'string' && typeof data?.k === 'string') {
      return JSON.parse(decryptBody(data, this.keys.privateKey));
    }
    if (!data || typeof data !== 'object') {
      throw new Error(`BIDV trả về dữ liệu lạ (HTTP ${status})`);
    }
    return data;
  }

  async getHistory(): Promise<Payment[]> {
    this.requireSession();
    const now = moment().tz('Asia/Ho_Chi_Minh');
    const oldest = now
      .clone()
      .subtract(this.config.get_transaction_day_limit, 'days');
    const rows: BidvTransaction[] = [];
    let cursor = {
      moreRecord: 'N',
      nextRunbal: '',
      postingDate: '',
      postingOrder: '',
    };

    for (let page = 0; page < MAX_PAGES; page++) {
      const result = await this.call(ENDPOINTS.history, {
        accNo: this.config.account,
        accType: 'D',
        toDate: now.format('YYYYMMDD'),
        fromDate: '',
        ...cursor,
      });
      if (String(result.code) === '98') {
        this.loggedIn = false;
        throw new Error('Phiên BIDV đã hết, bấm "Kết nối" để đăng nhập lại');
      }
      this.assertSuccess(result, 'Không lấy được lịch sử BIDV');
      const pageRows: BidvTransaction[] = result.txnList ?? [];
      rows.push(...pageRows);

      const last = pageRows[pageRows.length - 1];
      if (
        result.moreRecord !== 'Y' ||
        !last ||
        rows.length >= this.config.get_transaction_count_limit ||
        this.parseDate(last).isBefore(oldest)
      ) {
        break;
      }
      cursor = {
        moreRecord: 'Y',
        nextRunbal: last.balance,
        postingDate: last.postingDate,
        postingOrder: last.postingOrder,
      };
    }
    return this.mapTransactions(rows).filter((item) =>
      oldest.isBefore(item.date),
    );
  }

  private parseDate(item: BidvTransaction) {
    return moment.tz(
      `${item.txnDate} ${item.txnTime}`,
      'DD/MM/YYYY HH:mm:ss',
      true,
      'Asia/Ho_Chi_Minh',
    );
  }

  mapTransactions(transactions: BidvTransaction[]): Payment[] {
    return transactions.flatMap((item) => {
      const amount = Number(String(item.amount).replace(/,/g, ''));
      const date = this.parseDate(item);
      if (
        item.txnType !== '+' ||
        item.ccy !== 'VND' ||
        !item.refNo ||
        !(amount > 0) ||
        !date.isValid()
      ) {
        return [];
      }
      return {
        transaction_id: 'bidv-' + item.refNo,
        amount,
        content: item.txnRemark || '',
        date: date.toDate(),
        account_receiver: this.config.account,
        gate: GateType.BIDV,
      };
    });
  }
}
