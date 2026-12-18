// Test stand-in for the ohmyfave binary. Run as: node fake-ohmyfave.mjs <args>
// Appends one JSON line per invocation to $FAKE_OHMYFAVE_LOG with the exact
// argv it received, then behaves according to the first non-global argument.
import { appendFileSync } from 'node:fs';

const argv = process.argv.slice(2);
const startedAt = Date.now();
const globals = new Set(['--json']);
const rest = argv.filter((a) => !globals.has(a) && !/^--(state-dir|project|runtime-mode|workflows-mode)=/.test(a));
const cmd = rest[0] ?? '';
const json = argv.includes('--json');

function log(extra = {}) {
  if (process.env.FAKE_OHMYFAVE_LOG) {
    appendFileSync(
      process.env.FAKE_OHMYFAVE_LOG,
      `${JSON.stringify({ argv, cwd: process.cwd(), startedAt, endedAt: Date.now(), ...extra })}\n`,
    );
  }
}

function out(value, code = 0) {
  log({ code });
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
  process.exit(code);
}

switch (cmd) {
  case 'version':
    out({ harness: '0.1.0', name: 'OhMyFAVE', pinned_pi_version: '0.85.1', runtime_mode: 'specialized' });
    break;
  case 'fake-validation':
    out({ ok: false, error: 'validation error: bad input' }, 2);
    break;
  case 'fake-policy':
    out({ ok: false, error: 'policy denied: role devops cannot execute workflow' }, 3);
    break;
  case 'fake-notfound':
    out({ ok: false, error: 'not found: run nope' }, 4);
    break;
  case 'fake-garbage':
    log({ code: 0 });
    process.stdout.write('this is not json\n');
    process.exit(0);
    break;
  case 'fake-text':
    log({ code: 0 });
    process.stdout.write(json ? '{"ok":true}\n' : '# Report\n\nplain text body\n');
    process.exit(0);
    break;
  case 'fake-text-error':
    log({ code: 4 });
    process.stderr.write('error: not found: run run-missing\n');
    process.exit(4);
    break;
  case 'fake-big':
    log({ code: 0 });
    process.stdout.write('x'.repeat(4096));
    process.exit(0);
    break;
  case 'fake-sleep': {
    const ms = Number(rest[1] ?? '60000');
    setTimeout(() => out({ ok: true, slept: ms }), ms);
    break;
  }
  default:
    out({ ok: true, echo: rest });
}
