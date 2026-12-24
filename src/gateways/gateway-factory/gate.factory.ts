import { MBBankService } from './mbbank.services';
import { ACBBankService } from './acbbank.services';
import { TPBankService } from './tpbank.services';
import { GateConfig, GateType } from '../gate.interface';
import { EventEmitter2 } from '@nestjs/event-emitter';
import { Gate } from '../gates.services';
import { CaptchaSolverService } from 'src/captcha-solver/captcha-solver.service';
import { ProxyService } from '../../proxy/proxy.service';
import { TronUsdtBlockchainService } from './usdt-blockchain/tron-usdt-blockchain.services';
import { VCBBankService } from './vcb/vcbbank.services';
import { Bep20UsdtBlockchainService } from './usdt-blockchain/bep20-usdt-blockchain.services';
import { TechcombankService } from './techcombank.services';
import { VPBankService } from './vpbank.services';
import { VietinBankService } from './vietinbank.services';
import { BidvService } from './bidv.services';
import { OcbService } from './ocb.services';
import { TimoService } from './timo.services';

export class GateFactory {
  create(
    config: GateConfig,
    eventEmitter: EventEmitter2,
    captchaSolver: CaptchaSolverService,
    proxies: ProxyService,
  ): Gate {
    switch (config.type) {
      case GateType.TPBANK:
        const tpbank = new TPBankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return tpbank;
      case GateType.MBBANK:
        const mbbank = new MBBankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return mbbank;
      case GateType.ACBBANK:
        const acbbank = new ACBBankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return acbbank;
      case GateType.VCBBANK:
        const vcbbank = new VCBBankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return vcbbank;
      case GateType.TECHCOMBANK:
        const techcombank = new TechcombankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return techcombank;
      case GateType.VPBANK:
        return new VPBankService(config, eventEmitter, captchaSolver, proxies);
      case GateType.VIETINBANK:
        return new VietinBankService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
      case GateType.BIDV:
        return new BidvService(config, eventEmitter, captchaSolver, proxies);
      case GateType.OCB:
        return new OcbService(config, eventEmitter, captchaSolver, proxies);
      case GateType.TIMO:
        return new TimoService(config, eventEmitter, captchaSolver, proxies);
      case GateType.TRON_USDT_BLOCKCHAIN:
        const tronUsdtBlockchain = new TronUsdtBlockchainService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return tronUsdtBlockchain;

      case GateType.BEP20_USDT_BLOCKCHAIN:
        const bep20UsdtBlockchain = new Bep20UsdtBlockchainService(
          config,
          eventEmitter,
          captchaSolver,
          proxies,
        );
        return bep20UsdtBlockchain;

      default:
        throw new Error('Gate not found');
    }
  }
}
