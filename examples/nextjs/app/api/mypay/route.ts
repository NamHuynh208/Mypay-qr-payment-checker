import { createHash, timingSafeEqual } from 'node:crypto';
import { type Order, orders } from '../../../lib/orders';

const digest = (value: unknown) =>
  createHash('sha256').update(String(value)).digest();
// Banks can add words or spaces and change the letter case of a description.
const normalize = (value: unknown) =>
  String(value)
    .toUpperCase()
    .replace(/[^A-Z0-9]/g, '');

export async function POST(request: Request) {
  const { token, payment } = (await request.json().catch(() => null)) ?? {};
  const secret = process.env.MYPAY_WEBHOOK_TOKEN;
  if (!secret || !payment || !timingSafeEqual(digest(token), digest(secret))) {
    return new Response(null, { status: 401 });
  }

  const content = normalize(payment.content);
  const pending = orders()
    .prepare("SELECT * FROM orders WHERE status = 'pending' AND amount = ?")
    .all(payment.amount) as Order[];
  const order = pending.find((item) => content.includes(item.code));
  if (order) {
    // OR IGNORE: if Mypay sends a transaction again, no second order is paid.
    const { changes } = orders()
      .prepare(
        "UPDATE OR IGNORE orders SET status = 'paid', transaction_id = ? WHERE id = ? AND status = 'pending'",
      )
      .run(payment.transaction_id, order.id);
    if (changes) console.log(`Order ${order.id} is paid`); // Deliver the order here.
  }
  // Always answer 200 once handled, otherwise Mypay sends it again.
  return Response.json({ ok: true });
}
