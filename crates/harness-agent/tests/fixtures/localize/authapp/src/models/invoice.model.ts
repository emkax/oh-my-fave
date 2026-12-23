import { db } from '../db/connection';

export async function createInvoice(invoice) {
  return db.collection('invoices').insertOne(invoice);
}
