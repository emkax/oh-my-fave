export const config = {
  jwtSecret: process.env.JWT_SECRET,
  accessTtl: '15m',
  refreshTtl: '7d',
  refreshTtlMs: 7 * 24 * 3600 * 1000,
  stripeKey: process.env.STRIPE_KEY,
  smtpUrl: process.env.SMTP_URL,
  mailFrom: 'noreply@example.com',
  mongoUrl: process.env.MONGO_URL,
};
