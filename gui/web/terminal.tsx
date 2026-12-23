// xterm.js view bound to a server-side PTY over the WebSocket.
//
// The surface (background, cursor, selection) follows the FAVE GUI palette in
// styles.css. The 16 ANSI slots keep their usual meaning (red is an error,
// green is success) so shells and CLIs stay readable. The Rust TUIs draw their
// own truecolor palette (crates/*/src/tui/theme.rs) on top of this background;
// those files are unchanged by the GUI.

import { signal } from '@preact/signals';
import { FitAddon } from '@xterm/addon-fit';
import { type ITheme, Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import type { JSX } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import { socket } from './socket.ts';
import { terminalFontSize } from './state.ts';
import { copyText } from './ui.tsx';

export const TERMINAL_BG = '#0e0e0f';

export const TERMINAL_THEME: ITheme = {
  background: TERMINAL_BG,
  foreground: '#c9d1e3',
  cursor: '#ed8747',
  cursorAccent: TERMINAL_BG,
  selectionBackground: '#ed874755',
  selectionInactiveBackground: '#ed874733',
  scrollbarSliderBackground: '#ffffff14',
  scrollbarSliderHoverBackground: '#ffffff26',
  scrollbarSliderActiveBackground: '#ffffff33',
  black: '#1d1d1d',
  red: '#f87171',
  green: '#4ade80',
  yellow: '#fbbf24',
  blue: '#60a5fa',
  magenta: '#c084fc',
  cyan: '#22d3ee',
  white: '#c9d1e3',
  brightBlack: '#6c7793',
  brightRed: '#fca5a5',
  brightGreen: '#86efac',
  brightYellow: '#fcd34d',
  brightBlue: '#93c5fd',
  brightMagenta: '#d8b4fe',
  brightCyan: '#67e8f9',
  brightWhite: '#f5f5f5',
};

export const TERMINAL_FONT = "'JetBrains Mono', 'Cascadia Code', 'Fira Code', Menlo, Consolas, 'DejaVu Sans Mono', monospace";
export const FONT_MIN = 9;
export const FONT_MAX = 24;

/** Live facts about each terminal that the chrome shows (size, OSC title, unseen output). */
export interface TerminalMeta {
  cols: number;
  rows: number;
  title: string | null;
  unread: boolean;
}

export const terminalMeta = signal<Record<string, TerminalMeta>>({});

function patchMeta(id: string, patch: Partial<TerminalMeta>): void {
  const cur = terminalMeta.value[id] ?? { cols: 0, rows: 0, title: null, unread: false };
  const next = { ...cur, ...patch };
  if (next.cols === cur.cols && next.rows === cur.rows && next.title === cur.title && next.unread === cur.unread && terminalMeta.value[id]) return;
  terminalMeta.value = { ...terminalMeta.value, [id]: next };
}

const live = new Map<string, Terminal>();

export function clearTerminal(id: string): void {
  live.get(id)?.clear();
}

/** Copies the selection, or the whole scrollback when nothing is selected. */
export function copyTerminal(id: string): void {
  const t = live.get(id);
  if (!t) return;
  if (t.hasSelection()) {
    copyText(t.getSelection(), 'Selection copied');
    return;
  }
  const buf = t.buffer.active;
  const lines: string[] = [];
  for (let i = 0; i < buf.length; i++) lines.push(buf.getLine(i)?.translateToString(true) ?? '');
  while (lines.length && lines.at(-1) === '') lines.pop();
  copyText(lines.join('\n'), 'Terminal output copied');
}

export function zoomTerminals(delta: number | 'reset'): void {
  const next = delta === 'reset' ? 13 : terminalFontSize.value + delta;
  terminalFontSize.value = Math.min(FONT_MAX, Math.max(FONT_MIN, next));
}

export function focusTerminal(id: string): void {
  live.get(id)?.focus();
}

export function TerminalView({ id, visible }: { id: string; visible: boolean }): JSX.Element {
  const host = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const fit = useRef<FitAddon | null>(null);
  const shown = useRef(visible);
  shown.current = visible;
  const fontSize = terminalFontSize.value;

  const refit = (): void => {
    if (!host.current || host.current.offsetParent === null) return;
    try {
      fit.current?.fit();
    } catch {
      // Not laid out yet.
    }
  };

  useEffect(() => {
    if (!host.current) return;
    const t = new Terminal({
      theme: TERMINAL_THEME,
      fontFamily: TERMINAL_FONT,
      fontSize: terminalFontSize.peek(),
      // Line height stays 1 so box-drawing borders in the TUIs join up.
      lineHeight: 1,
      fontWeight: 'normal',
      fontWeightBold: 'bold',
      drawBoldTextInBrightColors: false,
      cursorBlink: true,
      cursorStyle: 'bar',
      cursorWidth: 2,
      cursorInactiveStyle: 'outline',
      scrollback: 10000,
      macOptionIsMeta: true,
      rightClickSelectsWord: true,
      allowProposedApi: false,
      convertEol: false,
    });
    const f = new FitAddon();
    t.loadAddon(f);
    t.open(host.current);
    term.current = t;
    fit.current = f;
    live.set(id, t);

    // Ctrl+Shift+C copies the selection; Ctrl+Shift+V is left to the browser's own paste.
    t.attachCustomKeyEventHandler((e) => {
      if (e.type !== 'keydown' || !e.ctrlKey || !e.shiftKey) return true;
      if (e.code === 'KeyC') {
        if (t.hasSelection()) copyText(t.getSelection(), 'Selection copied');
        e.preventDefault();
        return false;
      }
      return e.code !== 'KeyV';
    });

    let first = true;
    const detach = socket.attachTerminal(
      id,
      (data) => {
        t.write(data);
        if (!shown.current) patchMeta(id, { unread: true });
      },
      ({ replay }) => {
        // Re-attach after a reconnect replays recent output; clear first to avoid duplicates.
        if (!first) t.reset();
        first = false;
        if (replay) t.write(replay);
      },
    );
    const input = t.onData((d) => socket.input(id, d));
    const resize = t.onResize(({ cols, rows }) => {
      socket.resize(id, cols, rows);
      patchMeta(id, { cols, rows });
    });
    const title = t.onTitleChange((s) => patchMeta(id, { title: s.trim().slice(0, 160) || null }));
    const ro = new ResizeObserver(refit);
    ro.observe(host.current);
    // Web fonts can arrive after open(); measure again once they have.
    void document.fonts?.ready.then(refit);
    patchMeta(id, { cols: t.cols, rows: t.rows });

    return () => {
      ro.disconnect();
      input.dispose();
      resize.dispose();
      title.dispose();
      detach();
      live.delete(id);
      t.dispose();
      term.current = null;
    };
  }, [id]);

  useEffect(() => {
    const t = term.current;
    if (!t || t.options.fontSize === fontSize) return;
    t.options.fontSize = fontSize;
    refit();
  }, [fontSize]);

  useEffect(() => {
    if (!visible) return;
    patchMeta(id, { unread: false });
    requestAnimationFrame(() => {
      refit();
      term.current?.focus();
    });
  }, [visible]);

  return <div class="xterm-host" ref={host} style={{ display: visible ? 'block' : 'none' }} />;
}
