import { randomUUID } from 'crypto';
import { sleep } from 'src/shards/helpers/sleep';
import { Gate } from './gates.services';

export type LoginChallenge = {
  id: string;
  kind: 'captcha' | 'otp' | 'approve';
  message: string;
  image?: string;
};

const ANSWER_TIMEOUT_MS = 3 * 60 * 1000;

/**
 * A bank whose login needs its owner: typing a captcha or OTP, or approving in
 * the bank app. It logs in only when the owner presses "Kết nối", never from a
 * background scan, so failed logins cannot pile up and lock the account.
 */
export abstract class InteractiveGate extends Gate {
  private challenge?: LoginChallenge;
  private answer?: {
    resolve: (value: string) => void;
    reject: (error: Error) => void;
  };
  private loginPromise?: Promise<void>;
  private loginError?: string;
  private closed = false;

  abstract hasSession(): boolean;
  protected abstract login(): Promise<void>;

  connect(): Promise<void> {
    if (this.hasSession()) return Promise.resolve();
    this.loginError = undefined;
    this.loginPromise ??= this.login()
      .catch((error) => {
        this.loginError = error.message;
        throw error;
      })
      .finally(() => {
        this.loginPromise = undefined;
        this.challenge = undefined;
      });
    return this.loginPromise;
  }

  getLoginState() {
    return {
      connected: this.hasSession(),
      connecting: Boolean(this.loginPromise),
      challenge: this.challenge,
      error: this.loginError,
    };
  }

  answerChallenge(id: string, value: string): boolean {
    if (!this.answer || this.challenge?.id !== id) return false;
    this.answer.resolve(value);
    return true;
  }

  destroy() {
    super.destroy();
    this.closed = true;
    this.answer?.reject(new Error('Gateway đã bị tắt'));
  }

  protected async prepareSession() {
    this.requireSession();
  }

  protected requireSession() {
    if (!this.hasSession()) {
      throw new Error('Cần đăng nhập: bấm "Kết nối" ở mục Ngân hàng');
    }
  }

  protected async ask(
    kind: 'captcha' | 'otp',
    message: string,
    image?: string,
  ): Promise<string> {
    let timer: NodeJS.Timeout;
    try {
      return await new Promise<string>((resolve, reject) => {
        this.challenge = { id: randomUUID(), kind, message, image };
        this.answer = { resolve, reject };
        timer = setTimeout(
          () => reject(new Error('Quá thời gian nhập mã, hãy kết nối lại')),
          ANSWER_TIMEOUT_MS,
        );
        if (this.closed) reject(new Error('Gateway đã bị tắt'));
      });
    } finally {
      clearTimeout(timer);
      this.answer = undefined;
      this.challenge = undefined;
    }
  }

  /** Polls until the owner approves the login in the bank app. */
  protected async waitForApproval(
    message: string,
    isApproved: () => Promise<boolean>,
    pollMs = 3000,
  ) {
    this.challenge = { id: randomUUID(), kind: 'approve', message };
    const deadline = Date.now() + ANSWER_TIMEOUT_MS;
    while (!this.closed && Date.now() < deadline) {
      if (await isApproved()) return;
      await sleep(pollMs);
    }
    throw new Error('Chưa được duyệt trên app ngân hàng, hãy kết nối lại');
  }
}
