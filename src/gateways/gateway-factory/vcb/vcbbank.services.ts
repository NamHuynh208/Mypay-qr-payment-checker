import * as https from 'https';
import * as crypto from 'crypto';
import { Injectable } from '@nestjs/common';
import { v4 as uuidv4 } from 'uuid';
import * as moment from 'moment-timezone';

import {
  DEFAULT_VCB_USER_AGENT,
  GateType,
  Payment,
} from '../../gate.interface';
import { Gate } from '../../gates.services';
import { HttpsProxyAgent } from 'https-proxy-agent';
import { sleep } from 'src/shards/helpers/sleep';
import { VCBLoginDto, TransactionDto } from './vcb.bank.type';
import { Encrypt } from './encrypt';
import { axios } from 'src/shards/helpers/axios';

interface VCBResponse {
  code?: string;
  des?: string;
}

const VCB_API = 'https://digiapp.vietcombank.com.vn';
// environment.crcKey in VCB web main.js; X-Lim-ID = sha256(username + crcKey).
const VCB_CRC_KEY = '6q93-@u9';
const CAPTCHA_WRONG_CODE = '0111';
const SESSION_EXPIRED_CODES = ['108', '917'];
const MAX_CAPTCHA_ATTEMPTS = 3;
const MAX_HISTORY_PAGES = 20;

// CRC-16/ARC, same as the crc16() VCB web uses for X-Request-ID.
export function crc16(input: string): number {
  let crc = 0;
  for (const byte of Buffer.from(input, 'utf8')) {
    crc ^= byte;
    for (let i = 0; i < 8; i++) {
      crc = crc & 1 ? (crc >>> 1) ^ 0xa001 : crc >>> 1;
    }
  }
  return crc;
}

@Injectable()
export class VCBBankService extends Gate {
  private encrypt = new Encrypt();
  private sessionId: string | null = null;
  private cif: string | null = null;
  private mobileId: string | null = null;
  private clientId: string | null = null;

  private getUserAgent() {
    return this.config.user_agent?.trim() || DEFAULT_VCB_USER_AGENT;
  }

  private getBrowserMetadata() {
    const userAgent = this.getUserAgent();
    const edge = userAgent.match(/Edg\/([\d.]+)/);
    const chrome = userAgent.match(/(?:Chrome|CriOS)\/([\d.]+)/);
    const firefox = userAgent.match(/(?:Firefox|FxiOS)\/([\d.]+)/);
    const safari = userAgent.match(/Version\/([\d.]+).*Safari/);

    let browserName = 'Chrome';
    let browserVersion = chrome?.[1] || '';
    if (edge) {
      browserName = 'Microsoft Edge';
      browserVersion = edge[1];
    } else if (firefox) {
      browserName = 'Firefox';
      browserVersion = firefox[1];
    } else if (safari) {
      browserName = 'Safari';
      browserVersion = safari[1];
    }

    let deviceType = 'WINDOWS_WEB';
    if (/Macintosh|Mac OS X/i.test(userAgent)) {
      deviceType = 'MACOS_WEB';
    } else if (/Linux/i.test(userAgent) && !/Android/i.test(userAgent)) {
      deviceType = 'LINUX_WEB';
    }

    return {
      DT: deviceType,
      PM: browserName,
      OV: browserVersion,
    };
  }

  protected async prepareSession() {
    if (!this.sessionId) {
      await this.login();
    }
  }

  getAgent() {
    if (this.proxy != null) {
      if (this.proxy.username && this.proxy.username.length > 0) {
        return new HttpsProxyAgent(
          `${this.proxy.schema}://${this.proxy.username}:${this.proxy.password}@${this.proxy.ip}:${this.proxy.port}`,
        );
      }
      return new HttpsProxyAgent(
        `${this.proxy.schema}://${this.proxy.ip}:${this.proxy.port}`,
      );
    }
    return new https.Agent({
      secureOptions: crypto.constants.SSL_OP_LEGACY_SERVER_CONNECT,
    });
  }

  /**
   * vcb-sidecar (captcha + Chrome-TLS relay), when configured.
   * shortcut: the sidecar has no proxy support, so a gateway with a proxy talks to VCB directly.
   */
  private getSidecarUrl(): string | null {
    const url = process.env.VCB_SIDECAR_URL?.trim();
    return url && !this.proxy ? url.replace(/\/+$/, '') : null;
  }

  /** Same headers VCB web's interceptor sets; before login it hashes the literal "undefined". */
  private buildHeaders() {
    const username = this.sessionId ? this.config.login_id : String(undefined);
    return {
      'X-Request-ID':
        String(Date.now()) +
        String(Math.floor(100 * Math.random())) +
        crc16(username).toString(16),
      'X-Channel': 'Web',
      'X-Lim-ID': this.encrypt.sha256(username + VCB_CRC_KEY),
      'User-Agent': this.getUserAgent(),
      'Accept-Language': 'vi',
    };
  }

  private async makeRequest<T extends VCBResponse>(path: string, body: any) {
    const headers = this.buildHeaders();
    const encrypted = this.encrypt.encryptRequest(body);
    const sidecar = this.getSidecarUrl();
    const { data } = sidecar
      ? await axios.post(sidecar + '/relay', { path, headers, json: encrypted })
      : await axios.post(VCB_API + path, encrypted, {
          headers: {
            ...headers,
            Accept: 'application/json',
            'Content-Type': 'application/json',
            Referer: 'https://vcbdigibank.vietcombank.com.vn/',
          },
          httpsAgent: this.getAgent(),
        });

    try {
      return JSON.parse(this.encrypt.decryptResponse(data)) as T;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw new Error(`VCB response error for ${path}: ${message}`);
    }
  }

  private async solveCaptcha(captchaToken: string): Promise<string> {
    const sidecar = this.getSidecarUrl();
    if (sidecar) {
      const { data } = await axios.get<string>(
        `${sidecar}/captcha/${captchaToken}`,
        { responseType: 'text', validateStatus: () => true },
      );
      if (typeof data !== 'string' || !data.startsWith('OK|')) {
        throw new Error('Captcha error ' + data);
      }
      return data.split('|')[1];
    }

    const captcha = await axios.get(
      `${VCB_API}/utility-service/v2/captcha/MASS/${captchaToken}`,
      {
        responseType: 'arraybuffer',
        headers: {
          'User-Agent': this.getUserAgent(),
          Referer: 'https://vcbdigibank.vietcombank.com.vn/',
        },
        httpsAgent: this.getAgent(),
      },
    );
    return this.captchaSolver.solveCaptcha(
      Buffer.from(captcha.data, 'binary').toString('base64'),
    );
  }

  private async login() {
    // Bounded: a wrong captcha is common, but unlimited login attempts can lock the account.
    for (let attempt = 1; ; attempt++) {
      const loginRes = await this.loginOnce();
      if (
        loginRes.code !== CAPTCHA_WRONG_CODE ||
        attempt >= MAX_CAPTCHA_ATTEMPTS
      ) {
        return this.handleLoginResponse(loginRes);
      }
      await sleep(1000);
    }
  }

  private async loginOnce() {
    this.sessionId = null;
    const captchaToken = uuidv4();
    const captchaValue = await this.solveCaptcha(captchaToken);
    if (captchaValue.length !== 5) {
      throw new Error('Captcha value is invalid');
    }

    return this.makeRequest<VCBLoginDto>('/authen-service/v1/login', {
      captchaToken,
      captchaValue,
      password: this.config.password,
      user: this.config.login_id,
      browserId: this.config.device_id,
      mid: 6,
      lang: 'vi',
      E: null,
      sessionId: null,
      ...this.getBrowserMetadata(),
      appVersion: '',
    });
  }

  private handleLoginResponse(loginRes: VCBLoginDto) {
    if (loginRes.code == '00' && loginRes.sessionId && loginRes.userInfo) {
      this.sessionId = loginRes.sessionId;
      this.cif = loginRes.userInfo?.cif;
      this.mobileId = loginRes.userInfo?.mobileId;
      this.clientId = loginRes.userInfo?.clientId;
      return;
    }

    const description = loginRes.des || 'Unknown login error';
    const deviceHint =
      loginRes.code === '20231'
        ? '. device_id chưa được VCB xác thực; lấy lại device_id ngay trên trang VCB theo hướng dẫn trong README'
        : '';
    throw new Error(
      `VCB login failed (${
        loginRes.code || 'UNKNOWN'
      }): ${description}${deviceHint}`,
    );
  }

  private fetchHistoryPage(
    fromDate: string,
    toDate: string,
    pageIndex: number,
  ) {
    return this.makeRequest<TransactionDto>(
      '/bank-service/v1/transaction-history',
      {
        accountNo: this.config.account,
        accountType: 'D',
        fromDate,
        toDate,
        pageIndex,
        lengthInPage: this.config.get_transaction_count_limit,
        mid: 14,
        lang: 'vi',
        user: this.config.login_id,
        cif: this.cif,
        mobileId: this.mobileId,
        clientId: this.clientId,
        browserId: this.config.device_id,
        E: null,
        sessionId: this.sessionId,
        ...this.getBrowserMetadata(),
        appVersion: '',
      },
    );
  }

  /** All pages of the date range; nextIndex == 1 means VCB has another page. */
  private async fetchAllTransactions(fromDate: string, toDate: string) {
    const transactions: TransactionDto['transactions'] = [];
    for (let pageIndex = 0; pageIndex < MAX_HISTORY_PAGES; pageIndex++) {
      let data = await this.fetchHistoryPage(fromDate, toDate, pageIndex);
      if (SESSION_EXPIRED_CODES.includes(data.code) && pageIndex === 0) {
        await this.login();
        data = await this.fetchHistoryPage(fromDate, toDate, pageIndex);
      }
      if (data.code !== '00') {
        throw new Error(
          `VCB transaction history failed (${data.code || 'UNKNOWN'}): ${
            data.des || 'Unknown error'
          }`,
        );
      }
      if (!Array.isArray(data.transactions)) {
        throw new Error('VCB transaction history response has no transactions');
      }
      transactions.push(...data.transactions);
      if (data.transactions.length === 0 || Number(data.nextIndex) !== 1) {
        break;
      }
    }
    return transactions;
  }

  async getHistory(): Promise<Payment[]> {
    if (!this.sessionId) await this.login();

    try {
      const fromDate = moment()
        .tz('Asia/Ho_Chi_Minh')
        .subtract(this.config.get_transaction_day_limit, 'days')
        .format('DD/MM/YYYY');
      const toDate = moment().tz('Asia/Ho_Chi_Minh').format('DD/MM/YYYY');

      const transactions = await this.fetchAllTransactions(fromDate, toDate);

      // PostingDate: '2024-06-28',
      // PostingTime: '050359',
      const getDate = (PostingDate: string, PostingTime: string): Date => {
        const time = PostingTime.match(/.{1,2}/g);
        return moment
          .tz(
            PostingDate + ' ' + time.join(':'),
            'YYYY-MM-DD HH:mm:ss',
            'Asia/Ho_Chi_Minh',
          )
          .toDate();
      };

      const seen = new Set<string>();
      const payments = transactions
        .filter(
          (t) =>
            t.CD === '+' && !seen.has(t.Reference) && seen.add(t.Reference),
        )
        .map((t) => ({
          transaction_id: 'vcbbank-' + t.Reference,
          content: t.Description,
          amount: parseFloat(t.Amount.replaceAll(',', '')),
          date: getDate(t.PostingDate, t.PostingTime),
          gate: GateType.VCBBANK,
          account_receiver: this.config.account,
        }));

      return payments;
    } catch (error) {
      console.error('Error while fetching transaction history:', error);

      if (
        error.message.includes(
          'Client network socket disconnected before secure TLS connection was established',
        )
      ) {
        await sleep(10000);
      } else {
        this.sessionId = null;
      }

      if (error instanceof Error) {
        throw error;
      }
      throw new Error('Error while fetching transaction history');
    }
  }
}
