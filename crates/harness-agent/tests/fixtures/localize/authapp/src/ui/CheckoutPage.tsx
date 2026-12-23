import { formatCurrency } from '../utils/format';

export function CheckoutPage({ total }) {
  return <div className="checkout">Total: {formatCurrency(total)}</div>;
}
