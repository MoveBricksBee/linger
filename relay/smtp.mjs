// 唯一的发信实现。不引用其它项目。
import { randomBytes } from 'node:crypto';
import { connect as netConnect } from 'node:net';
import os from 'node:os';
import { connect as tlsConnect } from 'node:tls';

const TIMEOUT_MS = 12_000;

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function clientHostname() {
  const name = os.hostname().trim();
  return /^[A-Za-z0-9.-]+$/.test(name) && name !== '' ? name : 'localhost';
}

function messageIdDomain(from) {
  const at = from.lastIndexOf('@');
  const domain = at >= 0 ? from.slice(at + 1).replace(/[>\s]/g, '') : '';
  return domain === '' ? 'localhost' : domain;
}

function encodeSubject(value) {
  if (/^[\x20-\x7e]+$/.test(value)) return value;
  return `=?UTF-8?B?${Buffer.from(value).toString('base64')}?=`;
}

export function sendSmtpMail(config, mail) {
  const { host, port } = config;
  const implicitTls = config.secure !== false;
  return new Promise((resolve, reject) => {
    let settled = false;
    const conn = { socket: undefined, buffer: '' };
    const fail = (error) => {
      if (settled) return;
      settled = true;
      conn.socket?.destroy();
      reject(error instanceof Error ? error : new Error(String(error)));
    };
    const done = () => {
      if (settled) return;
      settled = true;
      resolve();
    };
    const attach = (socket) => {
      conn.socket = socket;
      socket.setTimeout(TIMEOUT_MS, () => fail(new Error('SMTP_TIMEOUT')));
      socket.on('error', fail);
      socket.on('data', (chunk) => {
        conn.buffer += chunk.toString('utf8');
      });
    };
    const readReply = async (expect) => {
      const deadline = Date.now() + TIMEOUT_MS;
      while (Date.now() < deadline) {
        const lines = conn.buffer.split(/\r?\n/).filter((line) => /^\d{3}[ -]/.test(line));
        const end = lines.findIndex((line) => line.charAt(3) === ' ');
        if (end >= 0) {
          conn.buffer = '';
          const reply = lines.slice(0, end + 1);
          const code = Number.parseInt(reply[end].slice(0, 3), 10);
          if (code !== expect) throw new Error(`SMTP_${code}:${reply[end].trim()}`);
          return reply;
        }
        await sleep(20);
      }
      throw new Error('SMTP_TIMEOUT');
    };
    const write = (line) => conn.socket?.write(`${line}\r\n`);
    const ehlo = async () => {
      write(`EHLO ${clientHostname()}`);
      return readReply(250);
    };
    const upgradeToTls = () => new Promise((ok, ko) => {
      const plain = conn.socket;
      plain.removeAllListeners('data');
      plain.removeAllListeners('error');
      plain.setTimeout(0);
      const tls = tlsConnect({ socket: plain, servername: host }, () => ok());
      tls.once('error', ko);
      attach(tls);
    });
    const run = async () => {
      await readReply(220);
      const capabilities = await ehlo();
      if (!implicitTls) {
        const offersStartTls = capabilities.some((line) => /^250[ -]STARTTLS\b/i.test(line));
        if (!offersStartTls && config.user !== undefined) {
          throw new Error('SMTP_STARTTLS_UNAVAILABLE: 服务器不支持 STARTTLS，拒绝明文发送密码');
        }
        if (offersStartTls) {
          write('STARTTLS');
          await readReply(220);
          await upgradeToTls();
          await ehlo();
        }
      }
      if (config.user !== undefined && config.pass !== undefined) {
        write('AUTH LOGIN');
        await readReply(334);
        write(Buffer.from(config.user).toString('base64'));
        await readReply(334);
        write(Buffer.from(config.pass).toString('base64'));
        await readReply(235);
      }
      write(`MAIL FROM:<${mail.from}>`);
      await readReply(250);
      write(`RCPT TO:<${mail.to}>`);
      await readReply(250);
      write('DATA');
      await readReply(354);
      const payload = [
        `From: ${mail.from}`,
        `To: ${mail.to}`,
        `Subject: ${encodeSubject(mail.subject)}`,
        `Date: ${new Date().toUTCString()}`,
        `Message-ID: <${randomBytes(12).toString('hex')}@${messageIdDomain(mail.from)}>`,
        'MIME-Version: 1.0',
        'Content-Type: text/plain; charset=utf-8',
        'Content-Transfer-Encoding: 8bit',
        '',
        mail.text.replace(/\r?\n/g, '\r\n').replace(/^\./gm, '..'),
        '.',
      ].join('\r\n');
      conn.socket?.write(`${payload}\r\n`);
      await readReply(250);
      write('QUIT');
      conn.socket?.end();
    };
    const socket = implicitTls
      ? tlsConnect({ host, port, servername: host }, () => { run().then(done, fail); })
      : netConnect({ host, port }, () => { run().then(done, fail); });
    attach(socket);
  });
}

export function sendMailFromEnv(env) {
  const host = String(env.LINGER_SMTP_HOST || '').trim();
  const from = String(env.LINGER_SMTP_FROM || '').trim();
  if (!host || !from) return undefined;
  const user = String(env.LINGER_SMTP_USER || '').trim();
  const pass = env.LINGER_SMTP_PASS === undefined ? '' : String(env.LINGER_SMTP_PASS);
  const secure = env.LINGER_SMTP_SECURE !== 'false' && env.LINGER_SMTP_SECURE !== '0';
  const config = {
    host,
    port: Number(env.LINGER_SMTP_PORT) || 465,
    from,
    secure,
    ...(user === '' ? {} : { user, pass }),
  };
  return (to, subject, text) => sendSmtpMail(config, { from, to, subject, text });
}
