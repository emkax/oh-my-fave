import { Router } from 'express';
import { sendEmail } from '../services/email.service';

export const notifyRouter = Router();
notifyRouter.post('/email', async (req, res) => res.json(await sendEmail(req.body.to, req.body.subject, req.body.body)));
