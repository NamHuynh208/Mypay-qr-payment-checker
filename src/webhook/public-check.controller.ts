import {
  Body,
  Controller,
  Headers,
  HttpCode,
  Post,
  UnauthorizedException,
} from '@nestjs/common';
import { CheckoutService } from 'src/payments/checkout.service';
import { CheckPaymentConditions } from 'src/shards/helpers/checkPaymentCondition';
import { WebhookService } from './webhook.service';

// Public (Cloudflare Access bypass on /api/public/*): merchants authenticate
// with their webhook token and only see payments matching that webhook.
@Controller('api/public')
export class PublicCheckController {
  constructor(
    private readonly webhookService: WebhookService,
    private readonly checkoutService: CheckoutService,
  ) {}

  @Post('check')
  @HttpCode(200)
  async check(
    @Headers('authorization') authorization: string | undefined,
    @Body() body: { content: string; amount: number },
  ) {
    const token = authorization?.startsWith('Bearer ')
      ? authorization.slice(7).trim()
      : undefined;
    const webhook = this.webhookService.findByToken(token);
    if (!webhook) throw new UnauthorizedException('Token không hợp lệ');

    const payment = await this.checkoutService.findTransfer(body, (item) =>
      webhook.conditions
        ? CheckPaymentConditions(item, webhook.conditions)
        : true,
    );
    return { paid: Boolean(payment), payment };
  }
}
