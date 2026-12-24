import { createHash, randomUUID } from 'crypto';
import * as moment from 'moment-timezone';
import { axios } from 'src/shards/helpers/axios';
import { GateType, Payment } from '../gate.interface';
import { InteractiveGate } from '../interactive.gate';

const API_URL = 'https://app2.timo.vn';
// Timo rejects /login with code 6777 when this is older than its web client.
const APP_VERSION = '337';
const SIGNATURE = `:WEB:WEB:${APP_VERSION}:WEB:desktop:chrome`;
const SPEND_ACCOUNT = '1025';

type TimoTransaction = {
  refNo?: string;
  txnAmount?: number;
  txnDesc?: string;
  txnTime?: string;
  transactionTime?: string;
};

const hash = (algorithm: string, value: string) =>
  createHash(algorithm).update(value).digest('hex');

export class TimoService extends InteractiveGate {
  private session?: { token: string; deviceKey: string };
  // Stable, so Timo keeps trusting this device after the first OTP.
  private readonly deviceId = hash(
    'sha256',
    `mypay:${this.config.name}:${this.config.login_id}`,
  ).slice(0, 32);
  private readonly contextId = `${hash(
    'sha256',
    `WEB.${this.deviceId}.${APP_VERSION}`,
  )}.${randomUUID()}`;

  hasSession() {
    return Boolean(this.session);
  }

  private async post(
    path: string,
    body: unknown,
    headers: Record<string, string>,
  ) {
    const { data, status } = await axios.post(API_URL + path, body, {
      headers: {
        Accept: 'application/json, text/plain, */*',
        'Content-Type': 'application/json; charset=UTF-8',
        Origin: 'https://my.timo.vn',
        Referer: 'https://my.timo.vn/',
        'User-Agent':
          'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36',
        'x-gofs-context-id': this.contextId,
        ...headers,
      },
      httpsAgent: await this.getProxyAgent(),
      proxy: false,
      validateStatus: () => true,
    });
    if (status === 403) {
      throw new Error('Timo chặn địa chỉ IP của server này');
    }
    if (!data || typeof data !== 'object') {
      throw new Error(`Timo trả về dữ liệu lạ (HTTP ${status})`);
    }
    return data;
  }

  protected login() {
    return this.signIn(true);
  }

  private async signIn(ownerPresent: boolean) {
    const device = { 'x-timo-devicereg': this.deviceId + SIGNATURE };
    let result = await this.post(
      '/login',
      {
        username: this.config.login_id,
        password: hash('sha512', this.config.password),
        lang: 'vn',
      },
      device,
    );

    // 6001: new device, 6006: two-factor.
    if ((result.code === 6001 || result.code === 6006) && result.data) {
      if (!ownerPresent) {
        throw new Error('Timo cần OTP: bấm "Kết nối" để đăng nhập lại');
      }
      const twoFactor = result.code === 6006;
      const otp = await this.ask(
        'otp',
        'Nhập OTP Timo vừa gửi qua SMS hoặc email',
      );
      result = await this.post(
        twoFactor ? '/login/afs/commit' : '/login/commit',
        {
          lang: 'vn',
          refNo: result.data.refNo,
          otp,
          securityChallenge: otp,
          securityCode: otp,
          ...(twoFactor ? { smsOTP: otp } : {}),
        },
        { ...device, token: result.data.token },
      );
    }

    if (result.code !== 200 || !result.data?.timoDeviceId) {
      const reason =
        result.code === 401
          ? 'sai số điện thoại hoặc mật khẩu'
          : result.code === 6777
          ? 'phiên bản web Timo đã đổi, cần cập nhật Mypay'
          : result.message || `mã ${result.code}`;
      throw new Error(`Timo từ chối đăng nhập: ${reason}`);
    }
    this.session = {
      token: result.data.token,
      deviceKey: result.data.timoDeviceId + SIGNATURE,
    };
  }

  async getHistory(): Promise<Payment[]> {
    this.requireSession();
    let result = await this.fetchHistory();
    if (result.code === 401) {
      // The device is trusted, so one sign-in usually needs no OTP.
      this.session = undefined;
      await this.signIn(false);
      result = await this.fetchHistory();
    }
    if (result.code !== 200 || !Array.isArray(result.data?.items)) {
      if (result.code === 401) this.session = undefined;
      throw new Error(
        `Không lấy được lịch sử Timo: ${result.message || `mã ${result.code}`}`,
      );
    }
    return this.mapTransactions(
      result.data.items.flatMap((group) => group.item ?? []),
    );
  }

  private fetchHistory() {
    const now = moment().tz('Asia/Ho_Chi_Minh');
    return this.post(
      '/user/account/transaction/list',
      {
        format: 'group',
        index: 0,
        offset: -1,
        accountNo: this.config.account,
        accountType: SPEND_ACCOUNT,
        fromDate: now
          .clone()
          .subtract(this.config.get_transaction_day_limit, 'days')
          .format('DD/MM/YYYY'),
        toDate: now.format('DD/MM/YYYY'),
      },
      {
        token: this.session.token,
        'x-timo-devicekey': this.session.deviceKey,
      },
    );
  }

  mapTransactions(transactions: TimoTransaction[]): Payment[] {
    return transactions
      .filter((item) => item.txnAmount > 0)
      .slice(0, this.config.get_transaction_count_limit)
      .flatMap((item) => {
        // "02/11/2024 16:27:00 +0700"; the zone is always Vietnam's.
        const time = (item.transactionTime || item.txnTime || '').slice(0, 19);
        const date = moment.tz(
          time,
          'DD/MM/YYYY HH:mm:ss',
          true,
          'Asia/Ho_Chi_Minh',
        );
        if (!date.isValid()) return [];
        const content = item.txnDesc || '';
        return {
          transaction_id:
            'timo-' +
            (item.refNo ||
              hash('sha256', `${time}|${item.txnAmount}|${content}`)),
          amount: item.txnAmount,
          content,
          date: date.toDate(),
          account_receiver: this.config.account,
          gate: GateType.TIMO,
        };
      });
  }
}
