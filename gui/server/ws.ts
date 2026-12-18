// WebSocket channel at /ws for live events and terminal I/O.
// The HTTP layer has already checked Host and Origin before the upgrade.
// The first message must be {t:'auth', token}; anything else, or no auth
// within 5 seconds, closes the socket. The token is never put in a URL.

import type { IncomingMessage } from 'node:http';
import type { Duplex } from 'node:stream';
import { WebSocket, WebSocketServer } from 'ws';
import type { App, ServerEvent } from './app.ts';
import { tokensEqual } from './http.ts';
import type { TerminalManager } from './terminals.ts';
import { ValidationError } from './validate.ts';
import type { StateWatcher } from './watcher.ts';

const AUTH_TIMEOUT_MS = 5000;
const MAX_PAYLOAD = 1024 * 1024;
const HIGH_WATER = 4 * 1024 * 1024;
const LOW_WATER = 1024 * 1024;

type ClientMessage = { t?: unknown; reqId?: unknown; [k: string]: unknown };

export interface WsHub {
  handleUpgrade(req: IncomingMessage, socket: Duplex, head: Buffer): void;
  clientCount(): number;
  close(): void;
}

export function createWsHub(options: {
  app: App;
  terminals: TerminalManager;
  watcher: StateWatcher;
  token: () => string;
}): WsHub {
  const { app, terminals, watcher } = options;
  const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_PAYLOAD, perMessageDeflate: false });
  let clients = 0;

  wss.on('connection', (ws: WebSocket) => {
    let authed = false;
    const attachments = new Map<string, () => void>();
    const paused = new Set<string>();
    let unsubscribe: (() => void) | undefined;
    let drainTimer: NodeJS.Timeout | undefined;

    const send = (msg: unknown): void => {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
    };
    const fail = (reqId: unknown, error: string): void => send({ t: 'error', reqId: typeof reqId === 'string' ? reqId : undefined, error });

    const checkDrain = (): void => {
      if (ws.bufferedAmount > LOW_WATER) return;
      for (const id of paused) terminals.setPaused(id, false);
      paused.clear();
      if (drainTimer) clearInterval(drainTimer);
      drainTimer = undefined;
    };

    const attach = (id: string): void => {
      if (attachments.has(id)) return;
      const { info, replay, detach } = terminals.attach(id, (data) => {
        send({ t: 'term.data', id, data });
        if (ws.bufferedAmount > HIGH_WATER && !paused.has(id)) {
          paused.add(id);
          terminals.setPaused(id, true);
          drainTimer ??= setInterval(checkDrain, 50);
        }
      });
      attachments.set(id, detach);
      send({ t: 'term.attached', term: info, replay });
    };

    const authTimer = setTimeout(() => {
      if (!authed) ws.close(4401, 'authentication timeout');
    }, AUTH_TIMEOUT_MS);

    ws.on('message', (raw, isBinary) => {
      let msg: ClientMessage;
      try {
        if (isBinary) throw new Error('binary');
        msg = JSON.parse(raw.toString()) as ClientMessage;
        if (!msg || typeof msg !== 'object') throw new Error('shape');
      } catch {
        if (!authed) ws.close(4400, 'bad message');
        else fail(undefined, 'messages must be JSON objects');
        return;
      }

      if (!authed) {
        if (msg.t === 'auth' && tokensEqual(options.token(), typeof msg.token === 'string' ? msg.token : undefined)) {
          authed = true;
          clearTimeout(authTimer);
          clients++;
          watcher.clientConnected();
          unsubscribe = app.events.subscribe((event: ServerEvent) => send({ t: 'event', event }));
          send({ t: 'ready', terminals: terminals.list(), workspace: app.workspace });
        } else {
          ws.close(4401, 'authentication failed');
        }
        return;
      }

      try {
        switch (msg.t) {
          case 'ping':
            send({ t: 'pong' });
            break;
          case 'term.list':
            send({ t: 'term.list', terminals: terminals.list() });
            break;
          case 'term.create': {
            const info = terminals.create({ kind: msg.kind, role: msg.role, cols: msg.cols, rows: msg.rows });
            send({ t: 'term.created', reqId: typeof msg.reqId === 'string' ? msg.reqId : undefined, term: info });
            attach(info.id);
            break;
          }
          case 'term.attach':
            attach(String(msg.id));
            break;
          case 'term.detach': {
            const id = String(msg.id);
            attachments.get(id)?.();
            attachments.delete(id);
            break;
          }
          case 'term.input':
            terminals.write(msg.id, msg.data);
            break;
          case 'term.resize':
            terminals.resize(msg.id, msg.cols, msg.rows);
            break;
          case 'term.kill': {
            const id = String(msg.id);
            attachments.get(id)?.();
            attachments.delete(id);
            terminals.kill(msg.id);
            send({ t: 'term.list', terminals: terminals.list() });
            break;
          }
          default:
            fail(msg.reqId, 'unknown message type');
        }
      } catch (e) {
        fail(msg.reqId, e instanceof ValidationError ? e.message : 'request failed');
      }
    });

    ws.on('close', () => {
      clearTimeout(authTimer);
      if (drainTimer) clearInterval(drainTimer);
      for (const id of paused) terminals.setPaused(id, false);
      for (const detach of attachments.values()) detach();
      attachments.clear();
      unsubscribe?.();
      if (authed) {
        clients--;
        watcher.clientDisconnected();
      }
    });
    ws.on('error', () => ws.terminate());
  });

  return {
    handleUpgrade(req, socket, head) {
      const path = (req.url ?? '').split('?')[0];
      if (path !== '/ws') {
        socket.write('HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n');
        socket.destroy();
        return;
      }
      wss.handleUpgrade(req, socket, head, (ws) => wss.emit('connection', ws, req));
    },
    clientCount: () => clients,
    close() {
      for (const c of wss.clients) c.terminate();
      wss.close();
    },
  };
}
