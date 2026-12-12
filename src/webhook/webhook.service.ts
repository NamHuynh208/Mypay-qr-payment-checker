import {
  BadRequestException,
  Injectable,
  Logger,
  NotFoundException,
  OnApplicationBootstrap,
} from '@nestjs/common';
import { timingSafeEqual } from 'crypto';
import * as Joi from 'joi';
import { axios } from 'src/shards/helpers/axios';

import { GateType, Payment } from '../gateways/gate.interface';
import { PaymentConfigService } from 'src/payment-config/payment-config.services';
import { CheckPaymentConditions } from 'src/shards/helpers/checkPaymentCondition';
import { Job, Queue, Worker } from 'bullmq';
import { ConfigService } from '@nestjs/config';
export interface WebhookConfig {
  name: string;
  url: string;
  token: string;
  conditions: {
    content_regex: string;
    account_regex: string;
  };
}
type JobData = { webhook: WebhookConfig; payment: Payment };

@Injectable()
export class WebhookService implements OnApplicationBootstrap {
  private logger = new Logger(WebhookService.name);
  private webhooks: WebhookConfig[] = [];
  private readonly queue: Queue<JobData>;

  constructor(
    private readonly configService: ConfigService,
    private readonly paymentConfigService: PaymentConfigService,
  ) {
    this.queue = new Queue('webhook', {
      connection: this.configService.get('redis'),
      defaultJobOptions: {
        removeOnComplete: {
          age: 1000 * 60 * 60 * 24 * 3,
        },
        attempts: 3,
        backoff: {
          type: 'exponential',
          delay: 1000 * 60 * 1,
        },
      },
    });
    this.createWorker();
  }
  async onApplicationBootstrap() {
    await this.reload();
  }

  async reload() {
    const webhookConfig =
      await this.paymentConfigService.getConfigPath<WebhookConfig>('webhooks');
    this.validateWebhooksConfig(webhookConfig);
    this.webhooks = webhookConfig;
  }

  /** Webhook whose token equals `token` (constant-time), or undefined. */
  findByToken(token?: string) {
    if (!token) return undefined;
    const given = Buffer.from(token);
    return this.webhooks.find((webhook) => {
      const stored = Buffer.from(webhook.token || '');
      return stored.length === given.length && timingSafeEqual(stored, given);
    });
  }

  list() {
    return this.webhooks.map((webhook) => ({
      name: webhook.name,
      url: webhook.url,
      tokenConfigured: Boolean(webhook.token),
      contentRegex: webhook.conditions?.content_regex ?? '.*',
      accountRegex: webhook.conditions?.account_regex ?? '.*',
    }));
  }

  /** Creates or edits a webhook; a blank token on edit keeps the stored one. */
  async save(
    input: {
      name: string;
      url: string;
      token?: string;
      contentRegex?: string;
      accountRegex?: string;
    },
    editingName?: string,
  ) {
    const name = (editingName || input.name || '').trim();
    if (!/^[a-zA-Z0-9_-]{3,50}$/.test(name)) {
      throw new BadRequestException(
        'Tên webhook 3-50 ký tự: chữ, số, gạch ngang, gạch dưới',
      );
    }
    const existing = this.webhooks.find((webhook) => webhook.name === name);
    if (editingName && !existing)
      throw new NotFoundException('Không tìm thấy webhook');
    if (!editingName && existing)
      throw new BadRequestException('Tên webhook đã tồn tại');

    const url = (input.url || '').trim();
    if (!/^https?:\/\/[^\s]+$/i.test(url)) {
      throw new BadRequestException(
        'URL phải bắt đầu bằng http:// hoặc https://',
      );
    }
    const token = input.token?.trim() || existing?.token;
    if (!token) throw new BadRequestException('Cần nhập token');
    const conditions = {
      content_regex: input.contentRegex?.trim() || '.*',
      account_regex: input.accountRegex?.trim() || '.*',
    };
    for (const pattern of Object.values(conditions)) {
      try {
        new RegExp(pattern);
      } catch {
        throw new BadRequestException(`Regex không hợp lệ: ${pattern}`);
      }
    }

    await this.paymentConfigService.setWebhook(name, {
      url,
      token,
      conditions,
    });
    await this.reload();
    return this.list().find((webhook) => webhook.name === name);
  }

  async remove(name: string) {
    if (!this.webhooks.some((webhook) => webhook.name === name)) {
      throw new NotFoundException('Không tìm thấy webhook');
    }
    await this.paymentConfigService.setWebhook(name, null);
    await this.reload();
  }

  /** Sends one sample payment straight away (no queue/retry) and reports the result. */
  async test(name: string) {
    const webhook = this.webhooks.find((item) => item.name === name);
    if (!webhook) throw new NotFoundException('Không tìm thấy webhook');
    const payment: Payment = {
      transaction_id: `TEST-${Date.now()}`,
      content: 'MYPAY TEST WEBHOOK',
      amount: 10000,
      date: new Date(),
      gate: GateType.VCBBANK,
      account_receiver: '0000000000',
    };
    const startedAt = Date.now();
    try {
      const response = await axios.post(
        webhook.url,
        { token: webhook.token, payment },
        { timeout: 10000, signal: AbortSignal.timeout(10000) },
      );
      return { ok: true, status: response.status, ms: Date.now() - startedAt };
    } catch (error) {
      return {
        ok: false,
        status: error.response?.status ?? null,
        error: error.message,
        ms: Date.now() - startedAt,
      };
    }
  }

  createWorker() {
    const worker = new Worker(
      'webhook',
      async (job: Job<JobData>) => {
        const { url, token } = job.data.webhook;
        const { payment } = job.data;

        const data = {
          token,
          payment,
        };
        await axios.post(url, data);
      },
      { connection: this.configService.get('redis'), concurrency: 5 },
    );
    worker.on('completed', (job) => {
      this.logger.log(`Job ${job.id} completed`);
    });
    worker.on('failed', (job, err) => {
      this.logger.error(`Job ${job.id} failed with ${err.message}`);
    });
  }

  validateWebhooksConfig(webhooksConfig: WebhookConfig[]) {
    const webhookConfigSchema = Joi.object({
      name: Joi.string().required(),
      url: Joi.string().required(),
      token: Joi.string().required(),
      conditions: Joi.object({
        content_regex: Joi.string().required(),
        account_regex: Joi.string().required(),
      }),
    });
    for (const webhookConfig of webhooksConfig) {
      const { error } = webhookConfigSchema.validate(webhookConfig);
      if (error) throw error;
    }
  }

  sendPayments(payments: Payment[]) {
    this.webhooks.forEach((webhook) => {
      const matchedPayments = payments.filter((payment) =>
        CheckPaymentConditions(payment, webhook.conditions),
      );
      matchedPayments.forEach((payment) => {
        this.queue.add(
          'webhook',
          { webhook, payment },
          {
            jobId: `${payment.transaction_id}-${webhook.name}`,
          },
        );
      });
    });
  }
}
