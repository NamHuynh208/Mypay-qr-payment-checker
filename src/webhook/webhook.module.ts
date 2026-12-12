import { Module } from '@nestjs/common';
import { PaymentsModule } from 'src/payments/payments.module';
import { PublicCheckController } from './public-check.controller';
import { WebhookService } from './webhook.service';
import { WebhookController } from './webhook.controller';

@Module({
  imports: [PaymentsModule],
  providers: [WebhookService],
  exports: [WebhookService],
  controllers: [WebhookController, PublicCheckController],
})
export class WebhookModule {}
