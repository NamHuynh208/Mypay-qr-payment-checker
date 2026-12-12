import { CanActivate, ExecutionContext, Injectable } from '@nestjs/common';
import { Request } from 'express';
import { CfAccessService } from './cf-access.service';

@Injectable()
export class AdminSessionGuard implements CanActivate {
  constructor(private readonly cfAccess: CfAccessService) {}

  async canActivate(context: ExecutionContext) {
    const request = context.switchToHttp().getRequest<Request>();
    (request as Request & { user: string }).user =
      await this.cfAccess.authenticate(request);
    return true;
  }
}
