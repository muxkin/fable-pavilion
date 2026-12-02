import { expect, it } from 'vitest';
import { unified } from 'unified';
import remarkParse from 'remark-parse';
import remarkMath from 'remark-math';
import { markdownSource } from '../src/shared/markdown-source';

function mathNodes(source: string) {
  const tree = unified().use(remarkParse).use(remarkMath).parse(markdownSource(source));
  const math: { value: string; parent: string }[] = [];
  const walk = (node: any, parent = '') => {
    if (node.type === 'math' || node.type === 'inlineMath') math.push({ value: node.value, parent });
    for (const child of node.children ?? []) walk(child, node.type);
  };
  walk(tree);
  return math;
}
it('keeps quoted display formulas in the quote without leaking quote markers into TeX', () => {
  const source = String.raw`> Conventional-cell defect formation energy:
>
> \[
> E_{\mathrm d}^{\mathrm{uc}}
> = E_D^{\mathrm{uc}} - E_0^{\mathrm{uc}}
> - \sum_i \Delta N_i \mu_i.
> \]
>
> Here, \(E_D\) is the defective-cell energy.`;
  expect(mathNodes(source)).toEqual([
    {
      value: String.raw`E_{\mathrm d}^{\mathrm{uc}}
= E_D^{\mathrm{uc}} - E_0^{\mathrm{uc}}
- \sum_i \Delta N_i \mu_i.`,
      parent: 'blockquote',
    },
    { value: 'E_D', parent: 'paragraph' },
  ]);
});
it('preserves greater-than operators and nested quotes, including single-line display math', () => {
  expect(mathNodes(String.raw`> > \[x > 0\]`)).toEqual([{ value: 'x > 0', parent: 'blockquote' }]);
  expect(mathNodes(String.raw`Before \[x > 0\] after`)).toEqual([{ value: 'x > 0', parent: 'root' }]);
  expect(mathNodes('> $$\n> x > 0\n> $$')).toEqual([{ value: 'x > 0', parent: 'blockquote' }]);
});
it('does not interpret LaTeX examples in inline, fenced or still-streaming code', () => {
  for (const code of [String.raw`\[x > 0\]`, String.raw`\(x > 0\)`, '$$x > 0$$']) {
    for (const source of [
      '`' + code + '`',
      '`` a ` ' + code + ' ``',
      '```tex\n' + code + '\n```',
      '~~~tex\n' + code + '\n~~~',
      '> ```tex\n> ' + code + '\n> ```',
      '```tex\n' + code,
    ]) {
      expect(markdownSource(source)).toBe(source);
      expect(mathNodes(source)).toEqual([]);
    }
  }
});

it('normalizes multi-line and inline $$ display math without dropping the first line or swallowing later prose', () => {
  const source = String.raw`- intro:

$$P^\perp(\Lambda) = P^\perp\!\Bigg(\left(
-\frac{3}{2}\,\mu_{\le U}^{*2}*(\tau_2\cdot\log)
\right)\!\Bigg|_I.$$

**Summary** with $x > 0$ and inline display $$a + b = c.$$

#### Next section

| Col | Formula |
| --- | --- |
| A | $$x^2$$ |`;

  const nodes = mathNodes(source);
  expect(nodes.map((n) => n.parent)).toEqual(['root', 'paragraph', 'root', 'paragraph']);
  expect(nodes[0].value).toContain(String.raw`P^\perp(\Lambda)`);
  expect(nodes[0].value).toContain(String.raw`-\frac{3}{2}`);
  expect(nodes[0].value).toContain(String.raw`\right)\!\Bigg|_I.`);
  expect(nodes[1].value).toBe('x > 0');
  expect(nodes[2].value).toBe('a + b = c.');
  expect(nodes[3].value).toBe('x^2');
});

it('keeps adjacent single-dollar spans intact when normalizing display dollars', () => {
  const source = 'Values $a$$b$ and escaped \\$$x$$ stay untouched.';
  expect(markdownSource(source)).toBe(source);
});
