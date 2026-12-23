import { stripe } from './stripe.client';

export async function chargeCard({ amount, currency, source }) {
  const cents = Math.round(amount * 100);
  return stripe.charges.create({ amount: cents, currency, source });
}

export async function refundPayment({ chargeId, amount }) {
  const cents = Math.floor(amount * 100);
  return stripe.refunds.create({ charge: chargeId, amount: cents });
}
