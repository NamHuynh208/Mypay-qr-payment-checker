import { Injectable, UnauthorizedException } from '@nestjs/common';
import { ConfigService } from '@nestjs/config';
import { createPublicKey, KeyObject, verify } from 'crypto';
import { Request } from 'express';

type Jwk = { kid: string; kty: string; n: string; e: string };

// Verifies the Cf-Access-Jwt-Assertion header Cloudflare Access adds to every
// request it lets through, so the app stays closed even if reached without it.
@Injectable()
export class CfAccessService {
  private keys = new Map<string, KeyObject>();
  private keysFetchedAt = 0;

  constructor(private readonly configService: ConfigService) {}

  async authenticate(request: Request): Promise<string> {
    if (this.configService.get('ADMIN_AUTH_DISABLED') === 'true') {
      return 'local-dev';
    }
    const teamDomain = this.configService.get<string>('CF_ACCESS_TEAM_DOMAIN');
    const audience = this.configService.get<string>('CF_ACCESS_AUD');
    const token = request.headers['cf-access-jwt-assertion'];
    if (!teamDomain || !audience || typeof token !== 'string') {
      throw new UnauthorizedException();
    }

    const payload = await this.verifyToken(token, teamDomain, audience);
    if (!payload) throw new UnauthorizedException();
    return payload.email || payload.common_name || payload.sub;
  }

  private async verifyToken(token: string, teamDomain: string, aud: string) {
    try {
      const [rawHeader, rawPayload, signature] = token.split('.');
      const header = this.decode(rawHeader);
      const payload = this.decode(rawPayload);
      if (header.alg !== 'RS256') return null;

      const key = await this.getKey(teamDomain, header.kid);
      const valid =
        key &&
        verify(
          'RSA-SHA256',
          Buffer.from(`${rawHeader}.${rawPayload}`),
          key,
          Buffer.from(signature, 'base64url'),
        );
      const audiences = [].concat(payload.aud);
      const now = Date.now() / 1000;
      const ok =
        valid &&
        payload.iss === `https://${teamDomain}` &&
        audiences.includes(aud) &&
        typeof payload.exp === 'number' &&
        payload.exp > now &&
        (payload.nbf === undefined || payload.nbf <= now + 60);
      return ok ? payload : null;
    } catch {
      return null;
    }
  }

  private async getKey(teamDomain: string, kid: string) {
    const stale = Date.now() - this.keysFetchedAt > 60 * 60 * 1000;
    // Refetch on unknown kid (key rotation), but at most once a minute.
    const canRefetch = Date.now() - this.keysFetchedAt > 60 * 1000;
    if (stale || (!this.keys.has(kid) && canRefetch)) {
      const response = await fetch(
        `https://${teamDomain}/cdn-cgi/access/certs`,
      );
      if (response.ok) {
        const { keys } = (await response.json()) as { keys: Jwk[] };
        this.keys = new Map(
          keys.map((jwk) => [
            jwk.kid,
            createPublicKey({ key: jwk, format: 'jwk' }),
          ]),
        );
        this.keysFetchedAt = Date.now();
      }
    }
    return this.keys.get(kid);
  }

  private decode(part: string) {
    return JSON.parse(Buffer.from(part, 'base64url').toString());
  }
}
