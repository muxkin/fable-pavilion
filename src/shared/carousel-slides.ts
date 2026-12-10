type Fence = { character: string; length: number };

const slideSeparator = /^[ \t]*<!--\s*slide\s*-->[ \t]*$/i;

function nextFence(line: string, active?: Fence): Fence | undefined {
  const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
  if (active) {
    return match?.[1][0] === active.character && match[1].length >= active.length && !match[2].trim()
      ? undefined
      : active;
  }
  if (!match || (match[1][0] === '`' && match[2].includes('`'))) return undefined;
  return { character: match[1][0], length: match[1].length };
}

function trimSlide(lines: string[]): string {
  return lines.join('\n').replace(/^(?:[ \t]*\n)+|(?:\n[ \t]*)+$/g, '');
}

/**
 * Split a `carousel` fenced code block body into individual Markdown slides
 * delimited by standalone `<!-- slide -->` HTML comments outside nested fences.
 */
export function splitCarouselSlides(source: string): string[] {
  const lines = source.split(/\r\n|\n|\r/);
  const slides: string[] = [];
  let current: string[] = [];
  let fence: Fence | undefined;

  for (const line of lines) {
    const previousFence = fence;
    fence = nextFence(line, fence);
    if (!fence && !previousFence && slideSeparator.test(line)) {
      const slide = trimSlide(current);
      if (slide.trim()) slides.push(slide);
      current = [];
      continue;
    }
    current.push(line);
  }

  const last = trimSlide(current);
  if (last.trim()) slides.push(last);
  return slides;
}
