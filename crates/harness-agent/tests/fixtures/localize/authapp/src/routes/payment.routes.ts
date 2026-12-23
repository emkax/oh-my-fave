import { Router } from 'express';
import { requireAuth } from '../middleware/authenticate';
import { chargeCard, refundPayment } from '../services/payment.service';

export const paymentRouter = Router();
paymentRouter.post('/charge', requireAuth, async (req, res) => res.json(await chargeCard(req.body)));
paymentRouter.post('/refund', requireAuth, async (req, res) => res.json(await refundPayment(req.body)));
