import express from 'express';
import { authRouter } from './routes/auth.routes';
import { paymentRouter } from './routes/payment.routes';
import { notifyRouter } from './routes/notify.routes';
import { logger } from './utils/logger';

export function createServer() {
  const app = express();
  app.use(express.json());
  app.use('/auth', authRouter);
  app.use('/payments', paymentRouter);
  app.use('/notify', notifyRouter);
  app.listen(3000, () => logger.info('listening on 3000'));
  return app;
}
