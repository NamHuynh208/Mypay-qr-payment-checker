import { ConfigService } from '@nestjs/config';
import { EventEmitter2 } from '@nestjs/event-emitter';
import { GatesManagerService } from 'src/gateways/gates-manager.services';
import { GateType, Payment } from 'src/gateways/gate.interface';
import { CheckoutService } from './checkout.service';

describe('CheckoutService', () => {
  let fastScanSec = 0;
  const target = {
    gatewayName: 'mb_bank_1',
    type: GateType.MBBANK,
    bankId: '970422',
    bankName: 'MB Bank',
    accountNo: '123456789',
    accountName: 'NGUYEN VAN A',
  };

  const gatesManager = {
    getPaymentTargets: jest.fn(() => [target]),
    scanGateOnce: jest.fn(),
  } as unknown as GatesManagerService;

  const configService = {
    get: jest.fn((key: string) => {
      if (key === 'PAYMENT_CHECK_TIMEOUT_SEC') return 30;
      if (key === 'PAYMENT_CHECK_INTERVAL_SEC') return 0;
      if (key === 'PAYMENT_CHECK_MAX_ATTEMPTS') return 2;
      if (key === 'PAYMENT_FAST_SCAN_INTERVAL_SEC') return fastScanSec;
      return undefined;
    }),
  } as unknown as ConfigService;

  const eventEmitter = {
    emit: jest.fn(),
  } as unknown as EventEmitter2;

  let service: CheckoutService;

  beforeEach(() => {
    jest.clearAllMocks();
    service = new CheckoutService(gatesManager, configService, eventEmitter);
  });

  it('creates a qr_only VietQR request with a unique transfer description', () => {
    const request = service.create({
      amount: 125000,
      gatewayName: target.gatewayName,
    });

    expect(request.description).toMatch(/^PAY[A-Z2-9]{9}$/);
    expect(request.qrUrl).toContain(
      'https://img.vietqr.io/image/970422-123456789-qr_only.png',
    );
    expect(request.qrUrl).toContain('amount=125000');
    expect(request.qrUrl).toContain(`addInfo=${request.description}`);
    expect(request.status).toBe('pending');
  });

  it('requires a minimum payment amount of 2,000 VND', () => {
    expect(() =>
      service.create({
        amount: 1999,
        gatewayName: target.gatewayName,
      }),
    ).toThrow('Số tiền phải là số nguyên từ 2.000');

    expect(
      service.create({
        amount: 2000,
        gatewayName: target.gatewayName,
      }).amount,
    ).toBe(2000);
  });

  it('marks the request successful only when account, amount and content match', async () => {
    const request = service.create({
      amount: 125000,
      gatewayName: target.gatewayName,
    });
    const payment: Payment = {
      transaction_id: 'mbbank-test-1',
      amount: request.amount,
      content: `NAPAS TRANSFER ${request.description}`,
      account_receiver: target.accountNo,
      gate: GateType.MBBANK,
      date: new Date(),
    };
    (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([payment]);

    const result = await service.verify(request.id);

    expect(result.status).toBe('success');
    expect(result.payment).toEqual(payment);
    expect(eventEmitter.emit).toHaveBeenCalledWith('payment.history-updated', [
      payment,
    ]);
  });

  it('returns failed when no transaction matches', async () => {
    const request = service.create({
      amount: 125000,
      gatewayName: target.gatewayName,
    });
    (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([]);

    const result = await service.verify(request.id);

    expect(result.status).toBe('failed');
    expect(result.failureReason).toBe(
      'Giao dịch thất bại, vui lòng kiểm tra lại',
    );
    expect(gatesManager.scanGateOnce).toHaveBeenCalledTimes(2);
  });

  describe('fast scan while a request is waiting', () => {
    beforeEach(() => {
      fastScanSec = 0.001;
      service = new CheckoutService(gatesManager, configService, eventEmitter);
    });
    afterEach(() => {
      fastScanSec = 0;
    });

    it('confirms the request in the background and then stops scanning', async () => {
      const request = service.create({
        amount: 50000,
        gatewayName: target.gatewayName,
      });
      const payment: Payment = {
        transaction_id: 'FT1',
        content: `CHUYEN TIEN ${request.description}`,
        amount: 50000,
        date: new Date(),
        gate: GateType.MBBANK,
        account_receiver: target.accountNo,
      };
      (gatesManager.scanGateOnce as jest.Mock)
        .mockResolvedValueOnce([])
        .mockResolvedValue([payment]);

      for (let i = 0; i < 50 && request.status !== 'success'; i++) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      expect(request.status).toBe('success');
      expect(request.payment).toEqual(payment);
      expect(eventEmitter.emit).toHaveBeenCalledWith(expect.any(String), [
        payment,
      ]);

      const calls = (gatesManager.scanGateOnce as jest.Mock).mock.calls.length;
      await new Promise((resolve) => setTimeout(resolve, 30));
      expect(gatesManager.scanGateOnce).toHaveBeenCalledTimes(calls);
    });

    it('runs one scan loop per gateway however many requests wait', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockImplementation(
        () => new Promise((resolve) => setTimeout(() => resolve([]), 20)),
      );
      service.create({
        amount: 50000,
        gatewayName: target.gatewayName,
      });
      service.create({ amount: 60000, gatewayName: target.gatewayName });
      await new Promise((resolve) => setTimeout(resolve, 10));
      expect(gatesManager.scanGateOnce).toHaveBeenCalledTimes(1);
      // Expire everything so the loop ends.
      (service as any).requests.forEach((r) => (r.expiresAt = new Date(0)));
      await new Promise((resolve) => setTimeout(resolve, 40));
    });

    it('keeps scanning after a merchant check until the 5-minute window ends', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([]);
      await service.findTransfer(
        { content: 'DH12345', amount: 1000 },
        () => true,
      );
      const until = (service as any).watchUntil.get(target.gatewayName);
      expect(until - Date.now()).toBeGreaterThan(4.9 * 60 * 1000);

      await new Promise((resolve) => setTimeout(resolve, 30));
      const during = (gatesManager.scanGateOnce as jest.Mock).mock.calls
        .length;
      expect(during).toBeGreaterThan(2);

      (service as any).watchUntil.set(target.gatewayName, 0);
      await new Promise((resolve) => setTimeout(resolve, 20));
      const stopped = (gatesManager.scanGateOnce as jest.Mock).mock.calls
        .length;
      await new Promise((resolve) => setTimeout(resolve, 20));
      expect(gatesManager.scanGateOnce).toHaveBeenCalledTimes(stopped);
    });
  });

  describe('findTransfer (merchant "Đã thanh toán" button)', () => {
    const transfer = (content: string, amount = 50000): Payment => ({
      transaction_id: content,
      content,
      amount,
      date: new Date(),
      gate: GateType.MBBANK,
      account_receiver: target.accountNo,
    });

    it('finds a recent transfer by content and exact amount', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([
        transfer('NGUYEN VAN B CK DH-12345', 49000),
        transfer('NGUYEN VAN B CK DH-12345'),
      ]);
      const found = await service.findTransfer(
        { content: 'dh12345', amount: 50000 },
        () => true,
      );
      expect(found?.amount).toBe(50000);
    });

    it('ignores payments the webhook is not allowed to see', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([
        transfer('CK DH12345'),
      ]);
      await expect(
        service.findTransfer(
          { content: 'DH12345', amount: 50000 },
          () => false,
        ),
      ).resolves.toBeNull();
    });

    it('scans a gateway at most once per 10 seconds', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockResolvedValue([]);
      await service.findTransfer(
        { content: 'DH12345', amount: 1000 },
        () => true,
      );
      await service.findTransfer(
        { content: 'DH12345', amount: 1000 },
        () => true,
      );
      expect(gatesManager.scanGateOnce).toHaveBeenCalledTimes(1);
    });

    it('rejects short codes and bad amounts', async () => {
      await expect(
        service.findTransfer({ content: 'DH1', amount: 1000 }, () => true),
      ).rejects.toThrow('6 ký tự');
      await expect(
        service.findTransfer({ content: 'DH12345', amount: -1 }, () => true),
      ).rejects.toThrow('amount');
    });

    it('reports bank failure instead of "not paid"', async () => {
      (gatesManager.scanGateOnce as jest.Mock).mockRejectedValue(
        new Error('VCB down'),
      );
      await expect(
        service.findTransfer({ content: 'DH12345', amount: 1000 }, () => true),
      ).rejects.toThrow('Không lấy được');
    });
  });
});
