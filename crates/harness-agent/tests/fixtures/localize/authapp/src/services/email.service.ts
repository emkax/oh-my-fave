import nodemailer from 'nodemailer';
import { config } from '../config';

const transport = nodemailer.createTransport(config.smtpUrl);

export async function sendEmail(to, subject, body) {
  return transport.sendMail({ from: config.mailFrom, to, subject, text: body });
}
