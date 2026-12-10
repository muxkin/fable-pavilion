import { mkdtemp, mkdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { createSSRApp, type VNode } from 'vue';
import { renderToString } from '@vue/server-renderer';
import { splitCarouselSlides } from '../src/shared/carousel-slides';
import { attachmentLinks, authorizeFile } from '../src/server/media';
import type { Message } from '../src/shared/types';

vi.mock('../src/web/theme/use-appearance', async () => {
  const { shallowRef } = await import('vue');
  const { defaults } = await import('../src/web/theme/palette');
  return {
    useAppearance: () => shallowRef({ settings: defaults, resolved: 'dark' }),
  };
});

import RichMessage from '../src/web/RichMessage';

const TINY_PNG = Buffer.from([
  0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52,
]);

async function renderMarkup(node: VNode) {
  return (await renderToString(createSSRApp({ render: () => node }))).replace(/^<!---->$/, '');
}

describe('carousel blocks', () => {
  it('splits slides on standalone <!-- slide --> comments while ignoring nested code fences', () => {
    const body = [
      '![方案 A · 内置模型版](/workspace/a.jpg)',
      '<!-- slide -->',
      '```html',
      '<!-- slide -->',
      '<p>inside nested fence</p>',
      '```',
      '  <!--  SLIDE  -->  ',
      '![方案 A · 对比版](/workspace/b.png)',
    ].join('\r\n');

    expect(splitCarouselSlides(body)).toEqual([
      '![方案 A · 内置模型版](/workspace/a.jpg)',
      '```html\n<!-- slide -->\n<p>inside nested fence</p>\n```',
      '![方案 A · 对比版](/workspace/b.png)',
    ]);
  });

  it('drops empty slides and returns empty array for blank carousel bodies', () => {
    expect(splitCarouselSlides('\n  <!-- slide --> \n\n')).toEqual([]);
    expect(splitCarouselSlides('<!-- slide -->\nSingle slide\n<!-- slide -->')).toEqual(['Single slide']);
  });

  it('renders carousel fenced blocks as interactive carousels with nested Markdown and guards recursion', async () => {
    const markdown = [
      '对比结果：',
      '',
      '````carousel',
      '![版本一](https://example.com/v1.png)',
      '<!-- slide -->',
      '```python',
      'print("slide two")',
      '```',
      '<!-- slide -->',
      '```carousel',
      'nested literal carousel',
      '```',
      '````',
    ].join('\n');

    const html = await renderMarkup(<RichMessage text={markdown} threadId="thread-1" />);
    expect(html).toContain('aria-roledescription="carousel"');
    expect(html).toContain('1 / 3');
    expect(html).toContain('并排');
    expect(html).toContain('aria-label="上一页"');
    expect(html).toContain('aria-label="下一页"');
    expect(html).toContain('aria-label="第 1 页"');
    expect(html).toContain('aria-label="第 2 页"');
    expect(html).toContain('aria-label="第 3 页"');
    expect(html).toContain('print(&quot;slide two&quot;)');
    // Nested carousel inside a slide stays a plain code block instead of recursing.
    expect(html).toContain('nested literal carousel');
    expect(html.match(/aria-roledescription="carousel"/g)).toHaveLength(1);
  });

  it('keeps empty carousel blocks and regular code blocks as plain code blocks', async () => {
    const html = await renderMarkup(
      <RichMessage text={'```carousel\n   \n```\n\n```ts\nconst x = 1;\n```'} threadId="thread-1" />,
    );
    expect(html).not.toContain('aria-roledescription="carousel"');
    expect(html).toContain('code-block');
  });

  it('authorizes images inside carousel blocks in chat messages and Markdown docs while blocking regular code blocks', async () => {
    const root = await mkdtemp(join(tmpdir(), 'carousel-media-'));
    try {
      const figsDir = join(root, 'figs');
      await mkdir(figsDir, { recursive: true });
      const slide1 = join(figsDir, 'plan_a.png');
      const slide2 = join(figsDir, 'plan_b.png');
      const docSlide = join(figsDir, 'doc_slide.png');
      const codeLiteral = join(figsDir, 'literal.png');
      await writeFile(slide1, TINY_PNG);
      await writeFile(slide2, TINY_PNG);
      await writeFile(docSlide, TINY_PNG);
      await writeFile(codeLiteral, TINY_PNG);

      const reportPath = join(root, 'walkthrough.md');
      await writeFile(
        reportPath,
        [
          '# Walkthrough',
          '````carousel',
          '![Slide](./figs/doc_slide.png)',
          '<!-- slide -->',
          '```md',
          '![Literal](./figs/literal.png)',
          '```',
          '````',
        ].join('\n'),
      );

      const text = [
        '```carousel',
        `![Plan A](${slide1})`,
        '<!-- slide -->',
        `![Plan B](${slide2})`,
        '```',
        '```md',
        `![Literal](${codeLiteral})`,
        '```',
        `See [walkthrough.md](${reportPath})`,
      ].join('\n');

      const links = attachmentLinks(text);
      expect(links).toContain(slide1);
      expect(links).toContain(slide2);
      expect(links).not.toContain(codeLiteral);

      const messages: Message[] = [{ id: 'm1', role: 'assistant', text }];
      expect(await authorizeFile(slide1, root, messages)).toBe(slide1);
      expect(await authorizeFile(slide2, root, messages)).toBe(slide2);
      await expect(authorizeFile(codeLiteral, root, messages)).rejects.toThrow();

      // 1-hop authorization for images inside a carousel in an authorized Markdown document.
      expect(await authorizeFile(docSlide, root, messages, reportPath)).toBe(docSlide);
      await expect(authorizeFile(codeLiteral, root, messages, reportPath)).rejects.toThrow();
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
});
