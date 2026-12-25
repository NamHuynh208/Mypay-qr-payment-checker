import { DatabaseSync } from 'node:sqlite';

export type Order = {
  id: string;
  amount: number;
  code: string;
  qr_url: string;
  status: 'pending' | 'paid';
};

let db: DatabaseSync | undefined;

// shortcut: SQLite on local disk; use Postgres/MySQL on serverless hosts such as Vercel.
export function orders() {
  if (!db) {
    db = new DatabaseSync(process.env.DB_PATH || 'shop.db');
    // UNIQUE transaction_id: one transaction can never pay for two orders.
    db.exec(`CREATE TABLE IF NOT EXISTS orders (
      id TEXT PRIMARY KEY,
      amount INTEGER NOT NULL,
      code TEXT NOT NULL UNIQUE,
      qr_url TEXT NOT NULL,
      status TEXT NOT NULL DEFAULT 'pending',
      transaction_id TEXT UNIQUE
    )`);
  }
  return db;
}

export function findOrder(id: string) {
  return orders().prepare('SELECT * FROM orders WHERE id = ?').get(id) as
    Order | undefined;
}
