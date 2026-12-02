function formatDisplayMath(body: string, value: string, start: number, end: number): string {
  const before = value.slice(value.lastIndexOf('\n', start - 1) + 1, start);
  const prefix = /^(\s*(?:>[^\S\n]*)*)/.exec(before)?.[1] ?? '';
  const ownLine = before === prefix;
  const after = value.slice(end).split('\n')[0];
  const leading = body.startsWith('\n') ? '' : `\n${prefix}`;
  const lastLine = body.slice(body.lastIndexOf('\n') + 1);
  const trailing = lastLine === prefix || (!prefix && lastLine.trim() === '') ? '' : `\n${prefix}`;
  return `${ownLine ? '' : `\n${prefix}`}$$${leading}${body}${trailing}$$${after.trim() ? `\n${prefix}` : ''}`;
}

function isBlankLineBreak(text: string, index: number): boolean {
  if (text[index] !== '\n') return false;
  let cursor = index + 1;
  while (cursor < text.length && (text[cursor] === ' ' || text[cursor] === '\t' || text[cursor] === '>')) {
    cursor++;
  }
  return text[cursor] === '\n';
}

/**
 * Normalize `$$...$$` display math delimiters onto their own lines so
 * `remark-math` (`micromark-extension-math`) never treats first-line formula
 * content as a fence info string (`meta`) or fails to close at an inline `$$`.
 */
function normalizeDisplayDollars(part: string, value: string, startOffset: number): string {
  if (!part.includes('$$')) return part;
  let out = '';
  let i = 0;
  while (i < part.length) {
    const ch = part[i];
    if (ch === '\\' && i + 1 < part.length) {
      out += part.slice(i, i + 2);
      i += 2;
      continue;
    }
    if (ch !== '$') {
      out += ch;
      i++;
      continue;
    }
    let run = 0;
    while (i + run < part.length && part[i + run] === '$') run++;
    if (run === 1) {
      let close = -1;
      let j = i + 1;
      while (j < part.length) {
        if (part[j] === '\\' && j + 1 < part.length) {
          j += 2;
          continue;
        }
        if (isBlankLineBreak(part, j)) break;
        if (part[j] === '$') {
          let closeRun = 0;
          while (j + closeRun < part.length && part[j + closeRun] === '$') closeRun++;
          if (closeRun === 1) {
            close = j;
            break;
          }
          j += closeRun;
          continue;
        }
        j++;
      }
      if (close !== -1) {
        out += part.slice(i, close + 1);
        i = close + 1;
      } else {
        out += '$';
        i++;
      }
      continue;
    }
    if (run !== 2) {
      out += part.slice(i, i + run);
      i += run;
      continue;
    }
    let close = -1;
    let j = i + 2;
    while (j < part.length) {
      if (part[j] === '\\' && j + 1 < part.length) {
        j += 2;
        continue;
      }
      if (isBlankLineBreak(part, j)) break;
      if (part[j] === '$') {
        let closeRun = 0;
        while (j + closeRun < part.length && part[j + closeRun] === '$') closeRun++;
        if (closeRun === 2) {
          close = j;
          break;
        }
        j += closeRun;
        continue;
      }
      j++;
    }
    if (close === -1) {
      out += '$$';
      i += 2;
      continue;
    }
    const body = part.slice(i + 2, close);
    const absStart = startOffset + i;
    const absEnd = startOffset + close + 2;
    const before = value.slice(value.lastIndexOf('\n', absStart - 1) + 1, absStart);
    const inTableRow = !body.includes('\n') && /^\s*(?:>\s*)*\|/.test(before);
    if (!body.trim() || inTableRow) {
      out += part.slice(i, close + 2);
      i = close + 2;
      continue;
    }
    const formatted = formatDisplayMath(body, value, absStart, absEnd);
    out += formatted;
    i = close + 2;
    if (formatted.endsWith('\n') || /\n\s*(?:>[^\S\n]*)*$/.test(formatted)) {
      while (i < part.length && (part[i] === ' ' || part[i] === '\t')) i++;
    }
  }
  return out;
}

/** Preserve Markdown containers when translating LaTeX display delimiters. */
export function markdownSource(text: string): string {
  const source = text.replace(/^\s*<proposed_plan>\s*\n([\s\S]*?)\n\s*<\/proposed_plan>\s*$/, '$1');
  function prose(value: string) {
    // Inline code may contain backticks and newlines; match its whole delimiter run.
    let consumed = 0;
    return value
      .split(/((?<!`)(`+)(?!`)[\s\S]*?(?<!`)\2(?!`))/g)
      .map((part, index) => {
        // split includes the nested delimiter capture as well as the whole code span.
        if (index % 3 === 1) {
          consumed += part.length;
          return part;
        }
        if (index % 3 === 2) return '';
        const startOffset = consumed;
        consumed += part.length;
        return normalizeDisplayDollars(part, value, startOffset)
          .replace(/\\\[([\s\S]*?)\\\]/g, (match, body: string, offset: number, input: string) => {
            const lineStart = input.lastIndexOf('\n', offset - 1);
            const before =
              lineStart === -1
                ? value.slice(value.lastIndexOf('\n', startOffset - 1) + 1, startOffset) + input.slice(0, offset)
                : input.slice(lineStart + 1, offset);
            const prefix = /^(\s*(?:>[^\S\n]*)*)/.exec(before)?.[1] ?? '';
            const ownLine = before === prefix;
            const after = input.slice(offset + match.length).split('\n')[0];
            const start = body.startsWith('\n') ? '' : `\n${prefix}`;
            const lastLine = body.slice(body.lastIndexOf('\n') + 1);
            const end = lastLine === prefix || (!prefix && lastLine.trim() === '') ? '' : `\n${prefix}`;
            return `${ownLine ? '' : `\n${prefix}`}$$${start}${body}${end}$$${after.trim() ? `\n${prefix}` : ''}`;
          })
          .replace(/\\\(([^\n]*?)\\\)/g, (_match, body: string) => `$${body}$`);
      })
      .join('');
  }
  let result = '',
    pending = '',
    fence: { character: string; length: number } | undefined;
  for (const line of source.match(/[^\n]*(?:\n|$)/g) ?? []) {
    if (!line) continue;
    const marker = /^[ \t]*(?:>[ \t]*)*(`{3,}|~{3,})(.*)/.exec(line);
    if (fence) {
      result += line;
      if (marker && marker[1][0] === fence.character && marker[1].length >= fence.length && !marker[2].trim())
        fence = undefined;
    } else if (marker) {
      result += prose(pending) + line;
      pending = '';
      fence = { character: marker[1][0], length: marker[1].length };
    } else pending += line;
  }
  return result + prose(pending);
}
