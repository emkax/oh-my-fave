import '@vscode/codicons/dist/codicon.css';
// FAVE brand typeface, bundled locally (CSP font-src 'self'; no network fonts).
import '@fontsource-variable/inter/wght.css';
import { render } from 'preact';
import { App } from './app.tsx';
import { startClient } from './state.ts';
import { token } from './api.ts';
import './styles.css';

function NoToken() {
  return (
    <div class="no-token">
      <h1>
        <span class="brand-oh">OhMy</span>
        <span class="brand-fave">FAVE</span>
      </h1>
      <p>
        This page needs the session link printed by the GUI server (it ends with <code>#token=…</code>). Start the GUI with{' '}
        <code>npm start</code> in <code>gui/</code>, or open the desktop app.
      </p>
    </div>
  );
}

const root = document.getElementById('root')!;
if (!token) {
  render(<NoToken />, root);
} else {
  startClient();
  render(<App />, root);
}
