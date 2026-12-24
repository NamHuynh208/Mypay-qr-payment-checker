import { createHash } from 'crypto';
import * as moment from 'moment-timezone';
import { axios } from 'src/shards/helpers/axios';
import { GateType, Payment } from '../gate.interface';
import { Gate } from '../gates.services';

const SERVICE_URL =
  'https://neo.vpbank.com.vn/cb/odata/ns/authenticationservice';

/**
 * Reads VPBank NEO's "chia sẻ biến động số dư" feed. login_id is the KeyShare
 * and password the PinShare, so the bank password is never needed and the
 * share can only read notifications.
 */
export class VPBankService extends Gate {
  private jwt?: string;

  protected async prepareSession() {
    if (!this.jwt) await this.login();
  }

  private async call(functionName: string, params: Record<string, string>) {
    const query = Object.entries(params)
      // OData string literal: a quote inside the value is doubled.
      .map(([k, v]) => `${k}='${encodeURIComponent(v.replace(/'/g, "''"))}'`)
      .join('&');
    const { data } = await axios.get(
      `${SERVICE_URL}/${functionName}?${query}`,
      {
        headers: {
          Accept: 'application/json',
          'User-Agent':
            'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36',
          ...(this.jwt ? { AuthKey: this.jwt } : {}),
        },
        httpsAgent: await this.getProxyAgent(),
        proxy: false,
      },
    );
    return data?.d;
  }

  private async login() {
    this.jwt = undefined;
    const share = await this.call('ValidationNonSecureNotificationShare', {
      KeyShare: this.config.login_id,
      PinShare: this.config.password,
    });
    if (share?.Status !== '1' || !share.Jwt) {
      throw new Error(
        'VPBank từ chối mã chia sẻ: kiểm tra KeyShare, PIN và hạn chia sẻ',
      );
    }
    this.jwt = share.Jwt;
  }

  async getHistory(): Promise<Payment[]> {
    const hadSession = Boolean(this.jwt);
    if (!hadSession) await this.login();
    try {
      return this.parseFeed(await this.fetchFeed());
    } catch (error) {
      this.jwt = undefined;
      if (!hadSession) throw error;
      // The share token expires without a distinct code: renew it once.
      await this.login();
      return this.parseFeed(await this.fetchFeed());
    }
  }

  private async fetchFeed(): Promise<string | null> {
    const feed = await this.call('GetNonSecureNotificationShare', {
      KeyShare: this.config.login_id,
      PinShare: this.config.password,
      AccountNumber: this.config.account,
    });
    if (!feed) throw new Error('VPBank không trả về thông báo số dư');
    return feed.Message;
  }

  /** Message is JSON: { group: ["VPB:26/01/2026 23:11|account|+1,000VND|balance|note"] } */
  parseFeed(message: string | null): Payment[] {
    if (!message) return [];
    const items = Object.values(JSON.parse(message)).flat() as string[];
    return items.flatMap((item) => {
      const [time = '', account = '', amountText = '', , ...note] =
        item.split('|');
      // An explicit "+" is required so money going out is never read as a payment.
      const amount = /^\+\s*([\d,]+)(?:\.0+)?\s*VND$/.exec(amountText.trim());
      const date = moment.tz(
        time.replace('VPB:', '').trim(),
        ['DD/MM/YYYY HH:mm:ss', 'DD/MM/YYYY HH:mm'],
        true,
        'Asia/Ho_Chi_Minh',
      );
      const otherAccount =
        /^\d+$/.test(account.trim()) && account.trim() !== this.config.account;
      if (!amount || !date.isValid() || otherAccount) return [];
      return {
        transaction_id:
          'vpbank-' + createHash('sha256').update(item).digest('hex'),
        amount: Number(amount[1].replace(/,/g, '')),
        content: note.join('|').trim(),
        date: date.toDate(),
        account_receiver: this.config.account,
        gate: GateType.VPBANK,
      };
    });
  }
}
