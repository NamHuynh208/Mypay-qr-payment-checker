import { ConfigService } from '@nestjs/config';
import { generateKeyPairSync, sign } from 'crypto';
import { Request } from 'express';
import { CfAccessService } from './cf-access.service';

describe('CfAccessService', () => {
  const team = 'team.cloudflareaccess.com';
  const aud = 'aud-123';
  const { publicKey, privateKey } = generateKeyPairSync('rsa', {
    modulusLength: 2048,
  });
  const jwk = { ...publicKey.export({ format: 'jwk' }), kid: 'k1' };
  const env: Record<string, string> = {
    CF_ACCESS_TEAM_DOMAIN: team,
    CF_ACCESS_AUD: aud,
  };
  let service: CfAccessService;

  const b64 = (value: object) =>
    Buffer.from(JSON.stringify(value)).toString('base64url');
  const makeToken = (claims: Record<string, unknown>, kid = 'k1') => {
    const head = `${b64({ alg: 'RS256', kid })}.${b64(claims)}`;
    return `${head}.${sign(
      'RSA-SHA256',
      Buffer.from(head),
      privateKey,
    ).toString('base64url')}`;
  };
  const valid = {
    iss: `https://${team}`,
    aud: [aud],
    email: 'me@example.com',
    exp: Date.now() / 1000 + 600,
  };
  const request = (token?: string) =>
    ({
      headers: token ? { 'cf-access-jwt-assertion': token } : {},
    }) as unknown as Request;

  beforeEach(() => {
    global.fetch = jest.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ keys: [jwk] }),
    });
    service = new CfAccessService({
      get: (key: string) => env[key],
    } as unknown as ConfigService);
  });

  it('accepts a valid Access token and returns the email', async () => {
    await expect(service.authenticate(request(makeToken(valid)))).resolves.toBe(
      'me@example.com',
    );
  });

  it.each([
    ['missing token', undefined],
    ['wrong audience', makeToken({ ...valid, aud: ['other'] })],
    ['wrong issuer', makeToken({ ...valid, iss: 'https://evil.example' })],
    ['expired', makeToken({ ...valid, exp: Date.now() / 1000 - 1 })],
    ['unknown key', makeToken(valid, 'k2')],
    [
      'tampered',
      makeToken(valid).replace(
        /\.[^.]+\./,
        `.${b64({ ...valid, email: 'x' })}.`,
      ),
    ],
  ])('rejects %s', async (_, token) => {
    await expect(service.authenticate(request(token))).rejects.toThrow();
  });

  it('rejects everything when Access is not configured', async () => {
    delete env.CF_ACCESS_AUD;
    await expect(
      service.authenticate(request(makeToken(valid))),
    ).rejects.toThrow();
    env.CF_ACCESS_AUD = aud;
  });
});
