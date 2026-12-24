import { Module } from '@nestjs/common';
import { GatesModule } from 'src/gateways/gates.module';
import { McpController } from 'src/mcp/mcp.controller';
import { PaymentsModule } from 'src/payments/payments.module';
import { WebhookModule } from 'src/webhook/webhook.module';
import {
  AdminController,
  AdminPageController,
  DemoController,
} from './admin.controller';
import { AdminSessionGuard } from './admin-session.guard';
import { AdminService } from './admin.service';
import { CfAccessService } from './cf-access.service';

@Module({
  imports: [GatesModule, PaymentsModule, WebhookModule],
  controllers: [
    AdminController,
    AdminPageController,
    DemoController,
    McpController,
  ],
  providers: [CfAccessService, AdminSessionGuard, AdminService],
})
export class AdminModule {}
