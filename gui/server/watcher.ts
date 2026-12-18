// Detects harness state changes made outside the GUI (the TUI, an agent
// session, or the CLI in another terminal) by polling a cheap signature of
// the state directory: harness.db and its WAL, plus workflow run files.
// Polling only runs while at least one client is connected.

import { readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import type { App } from './app.ts';

function statSig(path: string): string {
  try {
    const st = statSync(path);
    return `${st.size}:${Math.trunc(st.mtimeMs)}`;
  } catch {
    return '-';
  }
}

export function stateSignature(stateDir: string, project: string): string {
  const parts = [statSig(join(stateDir, 'harness.db')), statSig(join(stateDir, 'harness.db-wal'))];
  const runsDir = join(stateDir, 'projects', project, 'workflow-runs');
  try {
    for (const name of readdirSync(runsDir).sort()) {
      parts.push(`${name}=${statSig(join(runsDir, name, 'run.json'))}`);
    }
  } catch {
    parts.push('no-runs');
  }
  return parts.join('|');
}

export class StateWatcher {
  private readonly app: App;
  private readonly intervalMs: number;
  private timer: NodeJS.Timeout | undefined;
  private last = '';
  private clients = 0;

  constructor(app: App, intervalMs = 2000) {
    this.app = app;
    this.intervalMs = intervalMs;
    app.events.subscribe((e) => {
      // Re-baseline after our own mutations or a workspace switch so the
      // poller does not announce the same change a second time.
      if (e.type === 'state.changed' && e.reason !== 'external') this.rebaseline();
      if (e.type === 'workspace.changed' || e.type === 'settings.changed') this.rebaseline();
    });
  }

  private sig(): string {
    return stateSignature(this.app.stateDir, this.app.settings.project);
  }

  private rebaseline(): void {
    this.last = this.sig();
  }

  check(): boolean {
    const next = this.sig();
    if (next === this.last) return false;
    this.last = next;
    this.app.events.publish({ type: 'state.changed', reason: 'external' });
    return true;
  }

  clientConnected(): void {
    this.clients++;
    if (this.timer) return;
    this.rebaseline();
    this.timer = setInterval(() => this.check(), this.intervalMs);
    this.timer.unref();
  }

  clientDisconnected(): void {
    this.clients = Math.max(0, this.clients - 1);
    if (this.clients === 0) this.stop();
  }

  stop(): void {
    if (this.timer) clearInterval(this.timer);
    this.timer = undefined;
  }
}
