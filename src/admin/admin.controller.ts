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
import { readFileSync } from 'fs';
import * as path from 'path';
import { GateType } from 'src/gateways/gate.interface';
import { WebhookService } from 'src/webhook/webhook.service';
import { AdminSessionGuard } from './admin-session.guard';
import { AdminService } from './admin.service';

const DEMO_CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com",
  'font-src https://fonts.gstatic.com',
  "img-src 'self' data:",
  "connect-src 'none'",
  "frame-ancestors 'none'",
  "base-uri 'self'",
  "form-action 'none'",
].join('; ');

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

@Controller('demo')
export class DemoController {
  @Get()
  showDemo(@Res() response: Response) {
    const html = readFileSync(
      path.join(process.cwd(), 'admin-ui', 'admin.html'),
      'utf8',
    )
      .replace(/href="\/admin\.css(\?[^"]*)?"/, 'href="/demo/admin.css$1"')
      .replace(
        /<script\s+src="\/admin\.js(\?[^"]*)?"(\s+defer)?><\/script>/,
        '<script src="/demo/kit.js" defer></script>\n    <script src="/demo/demo.js" defer></script>\n    <script src="/demo/admin.js$1"$2></script>',
      );
    return response
      .setHeader('Content-Security-Policy', DEMO_CSP)
      .setHeader('X-Robots-Tag', 'noindex, nofollow')
      .type('html')
      .send(html);
  }

  @Get('admin.js')
  sendAdminJs(@Res() response: Response) {
    return response.sendFile(path.join(process.cwd(), 'public', 'admin.js'));
  }

  @Get('admin.css')
  sendAdminCss(@Res() response: Response) {
    return response.sendFile(path.join(process.cwd(), 'public', 'admin.css'));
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

  @Post('banks/:name/login')
  startBankLogin(@Param('name') name: string) {
    return this.adminService.startBankLogin(name);
  }

  @Get('banks/:name/login')
  getBankLogin(@Param('name') name: string) {
    return this.adminService.getBankLogin(name);
  }

  @Post('banks/:name/login/answer')
  answerBankLogin(
    @Param('name') name: string,
    @Body() body: { id: string; value: string },
  ) {
    return this.adminService.answerBankLogin(name, body.id, body.value);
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
