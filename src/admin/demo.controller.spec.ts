import { INestApplication } from '@nestjs/common';
import { ConfigService } from '@nestjs/config';
import { Test } from '@nestjs/testing';
import * as request from 'supertest';
import { WebhookService } from 'src/webhook/webhook.service';
import {
  AdminController,
  AdminPageController,
  DemoController,
} from './admin.controller';
import { AdminSessionGuard } from './admin-session.guard';
import { AdminService } from './admin.service';
import { CfAccessService } from './cf-access.service';

describe('DemoController', () => {
  let app: INestApplication;

  beforeAll(async () => {
    const moduleRef = await Test.createTestingModule({
      controllers: [DemoController, AdminPageController, AdminController],
      providers: [
        AdminSessionGuard,
        CfAccessService,
        {
          provide: ConfigService,
          useValue: { get: () => undefined },
        },
        { provide: AdminService, useValue: { getOverview: jest.fn() } },
        { provide: WebhookService, useValue: { list: jest.fn() } },
      ],
    }).compile();

    app = moduleRef.createNestApplication();
    await app.init();
  });

  afterAll(async () => {
    await app.close();
  });

  it.each(['/demo', '/demo/'])(
    'serves %s without auth and with a strict connect-src CSP',
    async (route) => {
      const res = await request(app.getHttpServer()).get(route).expect(200);
      expect(res.headers['content-security-policy']).toContain(
        "connect-src 'none'",
      );
      expect(res.headers['content-type']).toContain('text/html');
      const kit = res.text.indexOf('src="/demo/kit.js"');
      const demo = res.text.indexOf('src="/demo/demo.js"');
      const admin = res.text.indexOf('src="/demo/admin.js');
      expect(kit).toBeGreaterThan(-1);
      expect(demo).toBeGreaterThan(kit);
      expect(admin).toBeGreaterThan(demo);
      expect(res.text).toContain('href="/demo/admin.css');
      expect(res.text).not.toMatch(/href="\/admin\.css/);
      expect(res.text).not.toMatch(/src="\/admin\.js/);
    },
  );

  it('serves the real admin.js and admin.css under /demo', async () => {
    await request(app.getHttpServer()).get('/demo/admin.js').expect(200);
    await request(app.getHttpServer()).get('/demo/admin.css').expect(200);
  });

  it.each(['/', '/api/admin/overview'])(
    'still requires Cloudflare Access on %s',
    async (route) => {
      await request(app.getHttpServer()).get(route).expect(401);
    },
  );

  it('does not climb out of /demo', async () => {
    await request(app.getHttpServer())
      .get('/demo/../api/admin/overview')
      .expect(404);
  });
});
