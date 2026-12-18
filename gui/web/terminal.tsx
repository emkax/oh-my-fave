// xterm.js view bound to a server-side PTY over the WebSocket.

import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import type { JSX } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import { socket } from './socket.ts';

const THEME = {
  background: '#101216',
  foreground: '#d4d7de',
  cursor: '#7aa2f7',
  selectionBackground: '#2f4a7a',
  black: '#1d2027',
  red: '#f7768e',
  green: '#9ece6a',
  yellow: '#e0af68',
  blue: '#7aa2f7',
  magenta: '#bb9af7',
  cyan: '#7dcfff',
  white: '#c0caf5',
  brightBlack: '#4b5060',
  brightRed: '#ff8ea0',
  brightGreen: '#b4f08a',
  brightYellow: '#f3c983',
  brightBlue: '#9ab8ff',
  brightMagenta: '#cfb3ff',
  brightCyan: '#a4e2ff',
  brightWhite: '#ffffff',
};

export function TerminalView({ id, visible }: { id: string; visible: boolean }): JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const fit = useRef<FitAddon | null>(null);

  useEffect(() => {
    if (!host.current) return;
    const t = new Terminal({
      theme: THEME,
      fontFamily: "'JetBrains Mono', 'Cascadia Code', Menlo, Consolas, 'DejaVu Sans Mono', monospace",
      fontSize: 13,
      cursorBlink: true,
      allowProposedApi: false,
      scrollback: 5000,
      convertEol: false,
    });
    const f = new FitAddon();
    t.loadAddon(f);
    t.open(host.current);
    term.current = t;
    fit.current = f;

    let first = true;
    const detach = socket.attachTerminal(
      id,
      (data) => t.write(data),
      ({ replay }) => {
        // Re-attach after a reconnect replays recent output; clear first to avoid duplicates.
        if (!first) t.reset();
        first = false;
        if (replay) t.write(replay);
      },
    );
    const input = t.onData((d) => socket.input(id, d));
    const resize = t.onResize(({ cols, rows }) => socket.resize(id, cols, rows));
    const ro = new ResizeObserver(() => {
      if (host.current && host.current.offsetParent !== null) {
        try {
          f.fit();
        } catch {
          // Not laid out yet.
        }
      }
    });
    ro.observe(host.current);

    return () => {
      ro.disconnect();
      input.dispose();
      resize.dispose();
      detach();
      t.dispose();
      term.current = null;
    };
  }, [id]);

  useEffect(() => {
    if (!visible) return;
    requestAnimationFrame(() => {
      try {
        fit.current?.fit();
      } catch {
        // Not laid out yet.
      }
      term.current?.focus();
    });
  }, [visible]);

  return <div class="xterm-host" ref={host} style={{ display: visible ? 'block' : 'none' }} />;
}
