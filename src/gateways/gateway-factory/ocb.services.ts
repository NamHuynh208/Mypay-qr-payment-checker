import * as crypto from 'crypto';
import { AxiosResponse } from 'axios';
import * as moment from 'moment-timezone';
import { axios } from 'src/shards/helpers/axios';
import { GateType, Payment } from '../gate.interface';
import { InteractiveGate } from '../interactive.gate';

const ORIGIN = 'https://ocbomni.ocb.com.vn';
const ISSUER = 'https://identity-omni.ocb.com.vn';
const OIDC_URL = `${ISSUER}/auth/realms/backbase/protocol/openid-connect`;
const CLIENT_ID = 'bb-web-client';
const REDIRECT_PATH = '/select-context';
const USER_AGENT =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.0.0 Safari/537.36';
const MAX_LOGIN_STEPS = 20;

type OcbTransaction = {
  id?: string;
  reference?: string;
  arrangementId?: string;
  description?: string;
  creditDebitIndicator?: string;
  transactionAmountCurrency?: {
    amount?: string | number;
    currencyCode?: string;
  };
  creationTime?: string;
  bookingDate?: string;
};

type LoginForm = { url: string; fields: Record<string, string> };

const decodeHtml = (value = '') =>
  value
    .replace(/&quot;/g, '"')
    .replace(/&#(\d+);/g, (_, code) => String.fromCharCode(Number(code)))
    .replace(/&amp;/g, '&');

const attribute = (tag: string, name: string) =>
  decodeHtml(new RegExp(`\\s${name}\\s*=\\s*"([^"]*)"`, 'i').exec(tag)?.[1]);

/** Reads the first form of a Keycloak page. */
export function parseLoginForm(html: string, url: string): LoginForm | null {
  const form = /<form\b[^>]*>[\s\S]*?<\/form>/i.exec(html)?.[0];
  if (!form) return null;
  const fields: Record<string, string> = {};
  for (const [input] of form.matchAll(/<input\b[^>]*>/gi)) {
    const name = attribute(input, 'name');
    const type = attribute(input, 'type').toLowerCase();
    if (name && !['button', 'submit', 'checkbox', 'radio'].includes(type)) {
      fields[name] = attribute(input, 'value');
    }
  }
  const action = attribute(form.slice(0, form.indexOf('>') + 1), 'action');
  return { url: new URL(action || url, url).href, fields };
}

/** OCB OMNI: Keycloak login (PKCE), then an OTP or approval in the OCB app. */
export class OcbService extends InteractiveGate {
  private accessToken?: string;
  private refreshToken?: string;
  private expiresAt = 0;
  private arrangementId?: string;
  private cookies = new Map<string, string>();

  hasSession() {
    return Boolean(this.accessToken);
  }

  protected async login() {
    this.cookies.clear();
    const verifier = crypto.randomBytes(32).toString('base64url');
    const state = crypto.randomBytes(24).toString('base64url');
    let url = `${OIDC_URL}/auth?${new URLSearchParams({
      response_type: 'code',
      client_id: CLIENT_ID,
      redirect_uri: ORIGIN + REDIRECT_PATH,
      scope: 'openid',
      state,
      nonce: crypto.randomBytes(24).toString('base64url'),
      code_challenge: crypto
        .createHash('sha256')
        .update(verifier)
        .digest('base64url'),
      code_challenge_method: 'S256',
      ui_locales: 'vi',
    })}`;
    let response = await this.identityRequest(url);
    let passwordSent = false;
    let otpAttempts = 0;

    const submit = async (target: string, body: string) => {
      url = target;
      response = await this.identityRequest(target, body);
    };

    for (let step = 0; step < MAX_LOGIN_STEPS; step++) {
      if (response.headers.location) {
        const next = new URL(response.headers.location, url);
        if (next.origin === ORIGIN && next.pathname === REDIRECT_PATH) {
          const code = next.searchParams.get('code');
          if (!code || next.searchParams.get('state') !== state) {
            throw new Error('OCB trả về kết quả đăng nhập không hợp lệ');
          }
          await this.requestTokens({
            grant_type: 'authorization_code',
            code,
            redirect_uri: ORIGIN + REDIRECT_PATH,
            code_verifier: verifier,
          });
          return;
        }
        url = next.href;
        response = await this.identityRequest(url);
        continue;
      }

      const status = this.pollStatus(response);
      if (status?.status === 'CONFIRMED' && status.actionUrl) {
        await submit(
          new URL(status.actionUrl, url).href,
          'oob-authn-action=confirmation-continue',
        );
        continue;
      }
      if (status)
        throw new Error('Yêu cầu đăng nhập OCB bị từ chối hoặc hết hạn');

      const form = parseLoginForm(String(response.data), url);
      if (!form) {
        throw new Error(
          `Trang đăng nhập OCB không như dự kiến (HTTP ${response.status})`,
        );
      }
      const field = (pattern: RegExp) =>
        Object.keys(form.fields).find((name) => pattern.test(name));
      const username = field(/username/i);
      const password = field(/password/i);
      const otp = field(/otp|verification.?code|auth.?code/i);

      if (username || password) {
        if (passwordSent) {
          throw new Error('OCB từ chối: sai tên đăng nhập hoặc mật khẩu');
        }
        passwordSent = Boolean(password);
        if (username) form.fields[username] = this.config.login_id;
        if (password) form.fields[password] = this.config.password;
        form.fields.threatMetrixBrowserType = 'DESKTOP_BROWSER';
        await submit(form.url, new URLSearchParams(form.fields).toString());
      } else if (otp) {
        if (++otpAttempts > 3) throw new Error('Nhập sai OTP OCB 3 lần');
        form.fields[otp] = await this.ask('otp', 'Nhập OTP đăng nhập OCB OMNI');
        await submit(form.url, new URLSearchParams(form.fields).toString());
      } else {
        // The stock Backbase page and OCB's own page poll with different bodies.
        const pollBody = String(response.data).includes(
          'bb-check-device-continue-form',
        )
          ? 'oob-authn-action=confirmation-poll'
          : 'responseType=system-poll';
        await this.waitForApproval(
          'Mở app OCB OMNI và xác nhận đăng nhập',
          async () => {
            await submit(form.url, pollBody);
            const poll = this.pollStatus(response);
            if (poll?.status !== 'PENDING') return true;
            if (poll.actionUrl) form.url = new URL(poll.actionUrl, url).href;
            return false;
          },
        );
      }
    }
    throw new Error('Đăng nhập OCB qua quá nhiều bước, hãy thử lại');
  }

  private pollStatus(
    response: AxiosResponse,
  ): { status: string; actionUrl?: string } | undefined {
    try {
      const data = JSON.parse(response.data);
      return data?.status ? data : undefined;
    } catch {
      return undefined;
    }
  }

  /** Cookies and credentials only ever go to OCB's identity host. */
  private async identityRequest(url: string, body?: string) {
    if (new URL(url).origin !== ISSUER) {
      throw new Error('OCB chuyển đăng nhập sang địa chỉ lạ, đã dừng');
    }
    const response = await axios.request<string>({
      url,
      method: body === undefined ? 'GET' : 'POST',
      data: body,
      responseType: 'text',
      maxRedirects: 0,
      validateStatus: (status) => status < 500,
      headers: {
        'User-Agent': USER_AGENT,
        Accept: 'text/html, application/json',
        Cookie: [...this.cookies].map(([k, v]) => `${k}=${v}`).join('; '),
        ...(body === undefined
          ? {}
          : { 'Content-Type': 'application/x-www-form-urlencoded' }),
      },
      httpsAgent: await this.getProxyAgent(),
      proxy: false,
    });
    for (const cookie of response.headers['set-cookie'] || []) {
      const [pair] = cookie.split(';');
      const index = pair.indexOf('=');
      const name = pair.slice(0, index).trim();
      const value = pair.slice(index + 1).trim();
      if (!value || /;\s*max-age=0/i.test(cookie)) this.cookies.delete(name);
      else this.cookies.set(name, value);
    }
    return response;
  }

  private async requestTokens(payload: Record<string, string>) {
    const { data } = await this.identityRequest(
      `${OIDC_URL}/token`,
      new URLSearchParams({ ...payload, client_id: CLIENT_ID }).toString(),
    );
    const tokens = JSON.parse(data);
    if (!tokens.access_token) {
      this.accessToken = undefined;
      throw new Error('Phiên OCB đã hết, bấm "Kết nối" để đăng nhập lại');
    }
    this.accessToken = tokens.access_token;
    this.refreshToken = tokens.refresh_token || this.refreshToken;
    this.expiresAt = Date.now() + (Number(tokens.expires_in) || 300) * 1000;
  }

  private async apiGet(path: string) {
    // Refresh ahead of expiry, so a scan never starts with a dying token.
    if (Date.now() > this.expiresAt - 30_000) {
      await this.requestTokens({
        grant_type: 'refresh_token',
        refresh_token: this.refreshToken,
      });
    }
    const { data, status } = await axios.get(`${ORIGIN}/api/${path}`, {
      headers: {
        Accept: 'application/json',
        'User-Agent': USER_AGENT,
        Authorization: `Bearer ${this.accessToken}`,
      },
      httpsAgent: await this.getProxyAgent(),
      proxy: false,
      validateStatus: (code) => code < 500,
    });
    if (status === 401) {
      this.accessToken = undefined;
      throw new Error('Phiên OCB đã hết, bấm "Kết nối" để đăng nhập lại');
    }
    if (status !== 200) throw new Error(`OCB trả về HTTP ${status}`);
    return data;
  }

  async getHistory(): Promise<Payment[]> {
    this.requireSession();
    this.arrangementId ??= this.findArrangementId(
      await this.apiGet('arrangement-manager/client-api/v2/productsummary'),
    );
    const now = moment().tz('Asia/Ho_Chi_Minh');
    const query = new URLSearchParams({
      bookingDateGreaterThan: now
        .clone()
        .subtract(this.config.get_transaction_day_limit, 'days')
        .format('YYYY-MM-DD'),
      bookingDateLessThan: now.clone().add(1, 'day').format('YYYY-MM-DD'),
      arrangementId: this.arrangementId,
      from: '0',
      size: String(this.config.get_transaction_count_limit),
      orderBy: 'bookingDate',
      direction: 'DESC',
    });
    const data = await this.apiGet(
      `transaction-manager/client-api/v3/transactions?${query}`,
    );
    const rows = Array.isArray(data) ? data : data?.items;
    if (!Array.isArray(rows))
      throw new Error('OCB trả về lịch sử không hợp lệ');
    return this.mapTransactions(rows);
  }

  /** The account sits at an undocumented depth of the product summary. */
  findArrangementId(summary: unknown): string {
    const pending = [summary];
    while (pending.length) {
      const value = pending.pop() as any;
      if (!value || typeof value !== 'object') continue;
      const numbers = [value.BBAN, value.bban, value.accountNumber];
      if (value.id && numbers.some((n) => String(n) === this.config.account)) {
        return String(value.id);
      }
      pending.push(...Object.values(value));
    }
    throw new Error('Không thấy số tài khoản này trong OCB OMNI');
  }

  mapTransactions(transactions: OcbTransaction[]): Payment[] {
    return transactions.flatMap((item) => {
      const amount = Number(item.transactionAmountCurrency?.amount);
      const reference = item.id || item.reference;
      const date = this.parseDate(item.creationTime || item.bookingDate);
      if (
        item.creditDebitIndicator !== 'CRDT' ||
        item.transactionAmountCurrency?.currencyCode !== 'VND' ||
        !reference ||
        !(amount > 0) ||
        !date.isValid() ||
        (item.arrangementId && item.arrangementId !== this.arrangementId)
      ) {
        return [];
      }
      return {
        transaction_id: 'ocb-' + reference,
        amount,
        content: item.description || '',
        date: date.toDate(),
        account_receiver: this.config.account,
        gate: GateType.OCB,
      };
    });
  }

  private parseDate(value = '') {
    const date = moment.tz(value, moment.ISO_8601, true, 'Asia/Ho_Chi_Minh');
    const now = moment().tz('Asia/Ho_Chi_Minh');
    // Without a time, checkout would reject a payment that just arrived.
    return value.length === 10 && date.isSame(now, 'day') ? now : date;
  }
}
