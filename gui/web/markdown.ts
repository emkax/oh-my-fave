// Markdown for artifacts, reports and skill docs. Content can come from
// agents, so raw HTML is escaped, images are not loaded and only http(s),
// mailto and in-page links survive.

import { Marked, type Tokens } from 'marked';
import { escapeHtml } from './ui.tsx';

const SAFE_URL = /^(https?:|mailto:|#)/i;

const md = new Marked({
  gfm: true,
  breaks: false,
  renderer: {
    html({ text }: Tokens.HTML | Tokens.Tag): string {
      return escapeHtml(text);
    },
    link(this: { parser: { parseInline(t: Tokens.Link['tokens']): string } }, { href, title, tokens }: Tokens.Link): string {
      const text = this.parser.parseInline(tokens);
      if (!SAFE_URL.test(href.trim())) return text;
      const t = title ? ` title="${escapeHtml(title)}"` : '';
      return `<a href="${escapeHtml(href)}"${t} target="_blank" rel="noopener noreferrer">${text}</a>`;
    },
    image({ text }: Tokens.Image): string {
      return `<span class="md-image">[image: ${escapeHtml(text)}]</span>`;
    },
  },
});

export function renderMarkdown(src: string): string {
  return md.parse(src, { async: false }) as string;
}
