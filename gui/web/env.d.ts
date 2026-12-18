// esbuild bundles CSS imports into app.css.
declare module '*.css';

interface Window {
  ohmyfaveDesktop?: {
    pickFolder: () => Promise<string | null>;
  };
}
