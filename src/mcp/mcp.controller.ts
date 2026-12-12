import {
  Controller,
  Get,
  HttpCode,
  Post,
  Req,
  Res,
  UseGuards,
} from '@nestjs/common';
import { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { StreamableHTTPServerTransport } from '@modelcontextprotocol/sdk/server/streamableHttp.js';
import { Request, Response } from 'express';
import { randomBytes } from 'crypto';
import { z } from 'zod';
import { AdminSessionGuard } from 'src/admin/admin-session.guard';
import { AdminService } from 'src/admin/admin.service';
import { GatesManagerService } from 'src/gateways/gates-manager.services';
import { CheckoutService } from 'src/payments/checkout.service';
import { WebhookService } from 'src/webhook/webhook.service';

const json = (value: unknown) => ({
  content: [{ type: 'text' as const, text: JSON.stringify(value, null, 2) }],
});

// Stateless Streamable HTTP MCP endpoint; auth is the same Cloudflare Access
// check as the admin UI (clients send an Access service token).
@Controller('mcp')
@UseGuards(AdminSessionGuard)
export class McpController {
  constructor(
    private readonly adminService: AdminService,
    private readonly checkoutService: CheckoutService,
    private readonly webhookService: WebhookService,
    private readonly gatesManager: GatesManagerService,
  ) {}

  @Post()
  async handle(@Req() request: Request, @Res() response: Response) {
    const server = this.createServer();
    const transport = new StreamableHTTPServerTransport({
      sessionIdGenerator: undefined,
      enableJsonResponse: true,
    });
    response.on('close', () => {
      transport.close();
      server.close();
    });
    await server.connect(transport);
    await transport.handleRequest(request, response, request.body);
  }

  @Get()
  @HttpCode(405)
  notAllowed() {
    return { error: 'Method not allowed' };
  }

  private createServer() {
    const server = new McpServer({ name: 'mypay', version: '1.0.0' });

    server.registerTool(
      'get_overview',
      {
        description:
          'Tổng quan Mypay: số ngân hàng, trạng thái gateway, số giao dịch và tổng tiền nhận hôm nay, 5 giao dịch gần nhất.',
        inputSchema: {},
      },
      async () => json(await this.adminService.getOverview()),
    );

    server.registerTool(
      'list_banks',
      {
        description:
          'Danh sách tài khoản ngân hàng đã cấu hình và trạng thái đăng nhập của từng gateway.',
        inputSchema: {},
      },
      async () => json(await this.adminService.getBanks()),
    );

    server.registerTool(
      'list_transactions',
      {
        description:
          'Tìm giao dịch tiền vào đã ghi nhận (mới nhất trước). Lọc theo nội dung/mã giao dịch/tài khoản và loại ngân hàng.',
        inputSchema: {
          query: z
            .string()
            .optional()
            .describe('Chuỗi tìm trong mã giao dịch, nội dung, tài khoản'),
          gate: z
            .string()
            .optional()
            .describe('Loại ngân hàng, ví dụ VCBBANK, MBBANK'),
          limit: z.number().int().min(1).max(500).optional(),
        },
      },
      async ({ query, gate, limit }) =>
        json(this.adminService.getTransactions(query, gate, limit ?? 50)),
    );

    server.registerTool(
      'create_payment_request',
      {
        description:
          'Tạo yêu cầu thanh toán VietQR. Trả về id, nội dung chuyển khoản bắt buộc và qrUrl. Hết hạn sau 15 phút.',
        inputSchema: {
          amount: z.number().int().min(2000).describe('Số tiền VND'),
          gatewayName: z
            .string()
            .optional()
            .describe(
              'Tên gateway nhận tiền; bỏ trống để dùng gateway đầu tiên',
            ),
        },
      },
      async ({ amount, gatewayName }) => {
        const target =
          gatewayName || this.checkoutService.getTargets()[0]?.gatewayName;
        return json(
          this.checkoutService.create({ amount, gatewayName: target }),
        );
      },
    );

    server.registerTool(
      'verify_payment_request',
      {
        description:
          'Quét ngân hàng và kiểm tra yêu cầu thanh toán đã được chuyển khoản chưa. Có thể mất tới khoảng 1 phút.',
        inputSchema: {
          id: z.string().describe('id từ create_payment_request'),
        },
      },
      async ({ id }) => json(await this.checkoutService.verify(id)),
    );

    server.registerTool(
      'list_webhooks',
      {
        description: 'Danh sách webhook nhận thông báo giao dịch mới.',
        inputSchema: {},
      },
      async () => json(this.webhookService.list()),
    );

    const webhookFields = {
      url: z.string().describe('URL nhận POST, http(s)://'),
      contentRegex: z
        .string()
        .optional()
        .describe(
          'Regex lọc nội dung chuyển khoản, mặc định .* (mọi giao dịch)',
        ),
      accountRegex: z
        .string()
        .optional()
        .describe('Regex lọc số tài khoản nhận, mặc định .*'),
    };

    server.registerTool(
      'create_webhook',
      {
        description:
          'Tạo webhook mới. Mypay POST {token, payment} tới url mỗi khi có giao dịch khớp. Bỏ trống token để tự sinh; token chỉ được trả về một lần ở đây.',
        inputSchema: {
          name: z.string().describe('3-50 ký tự: chữ, số, _ hoặc -'),
          ...webhookFields,
          token: z.string().optional(),
        },
      },
      async ({ name, url, contentRegex, accountRegex, token }) => {
        const secret = token || randomBytes(24).toString('hex');
        const webhook = await this.webhookService.save({
          name,
          url,
          token: secret,
          contentRegex,
          accountRegex,
        });
        return json({ ...webhook, token: secret });
      },
    );

    server.registerTool(
      'update_webhook',
      {
        description:
          'Sửa webhook. Trường nào bỏ trống thì giữ nguyên (kể cả token).',
        inputSchema: {
          name: z.string(),
          url: webhookFields.url.optional(),
          contentRegex: webhookFields.contentRegex,
          accountRegex: webhookFields.accountRegex,
          token: z.string().optional(),
        },
      },
      async ({ name, ...changes }) => {
        const current = this.webhookService
          .list()
          .find((webhook) => webhook.name === name);
        if (!current) throw new Error('Không tìm thấy webhook');
        return json(
          await this.webhookService.save(
            {
              name,
              url: changes.url ?? current.url,
              token: changes.token,
              contentRegex: changes.contentRegex ?? current.contentRegex,
              accountRegex: changes.accountRegex ?? current.accountRegex,
            },
            name,
          ),
        );
      },
    );

    server.registerTool(
      'delete_webhook',
      {
        description: 'Xóa webhook. Không hoàn tác được.',
        inputSchema: { name: z.string() },
        annotations: { destructiveHint: true },
      },
      async ({ name }) => {
        await this.webhookService.remove(name);
        return json({ deleted: name });
      },
    );

    server.registerTool(
      'test_webhook',
      {
        description:
          'Gửi ngay một giao dịch mẫu (TEST-..., 10.000đ) tới webhook và báo HTTP status.',
        inputSchema: { name: z.string() },
      },
      async ({ name }) => json(await this.webhookService.test(name)),
    );

    server.registerTool(
      'set_bank_enabled',
      {
        description:
          'Bật hoặc tắt một gateway ngân hàng. Bật sẽ đăng nhập lại ngân hàng.',
        inputSchema: { name: z.string(), enabled: z.boolean() },
      },
      async ({ name, enabled }) =>
        json(await this.adminService.toggleBank(name, enabled)),
    );

    server.registerTool(
      'scan_gateway',
      {
        description:
          'Quét lịch sử giao dịch của một gateway ngay bây giờ và trả về giao dịch tìm thấy.',
        inputSchema: { name: z.string().describe('Tên gateway, ví dụ vcb_1') },
      },
      async ({ name }) => json(await this.gatesManager.scanGateOnce(name)),
    );

    server.registerTool(
      'get_payment_request',
      {
        description:
          'Xem trạng thái một yêu cầu thanh toán mà không quét ngân hàng.',
        inputSchema: { id: z.string() },
      },
      async ({ id }) => json(this.checkoutService.getById(id)),
    );

    return server;
  }
}
