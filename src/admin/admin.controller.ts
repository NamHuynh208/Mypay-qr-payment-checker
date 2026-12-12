import {
  Body,
  Controller,
  Delete,
  Get,
  Param,
  Patch,
  Post,
  Query,
  Req,
  Res,
  UseGuards,
} from '@nestjs/common';
import { Request, Response } from 'express';
import * as path from 'path';
import { GateType } from 'src/gateways/gate.interface';
import { WebhookService } from 'src/webhook/webhook.service';
import { AdminSessionGuard } from './admin-session.guard';
import { AdminService } from './admin.service';

@Controller()
@UseGuards(AdminSessionGuard)
export class AdminPageController {
  @Get()
  showAdmin(@Res() response: Response) {
    return response.sendFile(
      path.join(process.cwd(), 'admin-ui', 'admin.html'),
    );
  }
}

@Controller('api/admin')
@UseGuards(AdminSessionGuard)
export class AdminController {
  constructor(
    private readonly adminService: AdminService,
    private readonly webhookService: WebhookService,
  ) {}

  @Get('me')
  getMe(@Req() request: Request & { user: string }) {
    return { user: request.user };
  }

  @Get('overview')
  getOverview() {
    return this.adminService.getOverview();
  }

  @Get('banks')
  getBanks() {
    return this.adminService.getBanks();
  }

  @Post('banks')
  createBank(
    @Body()
    body: {
      name: string;
      type: GateType;
      enabled?: boolean;
      loginId?: string;
      password?: string;
      account: string;
      accountName?: string;
      bankId?: string;
      deviceId?: string;
      userAgent?: string;
    },
  ) {
    return this.adminService.createBank(body);
  }

  @Patch('banks/:name/toggle')
  toggleBank(@Param('name') name: string, @Body() body: { enabled: boolean }) {
    return this.adminService.toggleBank(name, body.enabled === true);
  }

  @Patch('banks/:name')
  updateBank(
    @Param('name') name: string,
    @Body()
    body: {
      type?: GateType;
      enabled?: boolean;
      loginId?: string;
      password?: string;
      account?: string;
      accountName?: string;
      bankId?: string;
      deviceId?: string;
      userAgent?: string;
    },
  ) {
    return this.adminService.updateBank(name, body);
  }

  @Get('transactions')
  getTransactions(
    @Query('query') query?: string,
    @Query('gate') gate?: string,
    @Query('limit') limit?: number,
  ) {
    return this.adminService.getTransactions(query, gate, limit);
  }

  @Get('webhooks')
  getWebhooks() {
    return this.webhookService.list();
  }

  @Post('webhooks')
  createWebhook(@Body() body: WebhookInput) {
    return this.webhookService.save(body);
  }

  @Patch('webhooks/:name')
  updateWebhook(@Param('name') name: string, @Body() body: WebhookInput) {
    return this.webhookService.save(body, name);
  }

  @Delete('webhooks/:name')
  async deleteWebhook(@Param('name') name: string) {
    await this.webhookService.remove(name);
    return { deleted: true };
  }

  @Post('webhooks/:name/test')
  testWebhook(@Param('name') name: string) {
    return this.webhookService.test(name);
  }
}

type WebhookInput = {
  name: string;
  url: string;
  token?: string;
  contentRegex?: string;
  accountRegex?: string;
};
