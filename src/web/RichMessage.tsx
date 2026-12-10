import { h, shallowRef } from 'vue';
import { tsxComponent } from './tsx-component';
import { memoizeRender, watchRender, writeRef } from './render-effects';
import { remarkUserBreaks } from '../shared/remark-user-breaks';
import './code-block.css';
import { remarkChemicalFormulas } from '../shared/chemical-formulas';
import './math-typography.css';
import { markdownSource } from '../shared/markdown-source';
import { browserId } from './browser-id';
import { Icon } from './Icon';
import { CarouselBlock } from './CarouselBlock';
import { WritingBlock } from './WritingBlock';
import { splitWritingBlocks } from './writing-blocks';
import { splitCarouselSlides } from '../shared/carousel-slides';
import { defaultUrlTransform, renderMarkdown, type MarkdownComponents } from './markdown';
import remarkGfm from 'remark-gfm';
import DOMPurify from 'dompurify';
import {
  attachmentInfo,
  isBareRelativeAssetPath,
  localReference,
  remarkFileCitations,
  resolveMarkdownAssetPath,
} from '../shared/attachments';
import type { LocalAssetResolver, SiblingAttachment } from './AttachmentAccess';
import { FileAttachment as LocalLink } from './FileAttachment';
import { Media } from './MediaAttachment';
import { useSwarmAccess } from './SwarmAccess';
import { useVisible } from './useVisible';
import { highlightedCode } from './highlighted-code';
import { SourceText } from './SourceText';
import { useAppearance } from './theme/use-appearance';
import { selectedTheme, themeTokens } from './theme/palette';

const htmlCache = new Map<string, string>();
const CodeBlock = tsxComponent(function CodeBlock(_props: {
  text: string;
  language: string;
  streaming: boolean;
}) {
  const readAppearance = useAppearance();
  const readDiagramPalette = memoizeRender();
  const wrapState = shallowRef(false);
  const setWrap = writeRef(wrapState);
  const copiedState = shallowRef(false);
  const setCopied = writeRef(copiedState);
  const copyTimer: { current: ReturnType<typeof setTimeout> | undefined } = { current: undefined };
  const { ref, visible: intersectionVisible } = useVisible();
  const htmlState = shallowRef('');
  const setHtml = writeRef(htmlState);
  const errorState = shallowRef('');
  const setError = writeRef(errorState);
  const afterRender = watchRender();
  const watchHtml = watchRender();
  return ({ text, language, streaming }) => {
    const { settings, resolved } = readAppearance.value;
    const diagramPalette = readDiagramPalette(
      () => (language === 'mermaid' ? themeTokens(selectedTheme(settings, resolved)) : null),
      [language, settings, resolved],
    );
    const wrap = wrapState.value;
    const copied = copiedState.value;

    afterRender(() => () => clearTimeout(copyTimer.current), []);
    const visible = intersectionVisible.value;
    const html = htmlState.value;
    const error = errorState.value;
    watchHtml(() => {
      let disposed = false;
      setHtml('');
      setError('');
      if (!visible || streaming || !language) return;
      const key = language + (diagramPalette ? JSON.stringify(diagramPalette) : '') + '\n' + text;
      const cached = htmlCache.get(key);
      if (cached) {
        setHtml(cached);
        return;
      }
      void (async () => {
        try {
          let result: string;
          if (language === 'mermaid') {
            const { default: mermaid } = await import('mermaid');
            mermaid.initialize({
              startOnLoad: false,
              securityLevel: 'strict',
              maxTextSize: 100000,
              htmlLabels: false,
              flowchart: { htmlLabels: false },
              theme: 'base',
              themeVariables: {
                darkMode: resolved === 'dark',
                background: diagramPalette!['--surface'],
                primaryColor: diagramPalette!['--soft'],
                primaryTextColor: diagramPalette!['--on-soft'],
                primaryBorderColor: diagramPalette!['--outline'],
                lineColor: diagramPalette!['--muted'],
                textColor: diagramPalette!['--ink'],
                secondaryColor: diagramPalette!['--surface-hover'],
                tertiaryColor: diagramPalette!['--surface-active'],
              },
            });
            result = DOMPurify.sanitize((await mermaid.render(`diagram-${browserId()}`, text)).svg, {
              USE_PROFILES: { svg: true, svgFilters: true },
            });
          } else {
            const formatted = await highlightedCode(text, language);
            if (!formatted) return;
            result = formatted;
          }
          if (!disposed) {
            setHtml(result);
            htmlCache.set(key, result);
            if (htmlCache.size > 64) htmlCache.delete(htmlCache.keys().next().value!);
          }
        } catch {
          if (!disposed) setError(language === 'mermaid' ? '图表暂无法解析，保留原文' : '');
        }
      })();
      return () => {
        disposed = true;
      };
    }, [text, language, streaming, visible, diagramPalette]);
    return (
      <div
        ref={ref}
        class={`code-block ${language === 'mermaid' ? 'diagram' : ''}`}
      >
        <div class="code-toolbar">
          <span class="code-language">
            <Icon name="code" size={15} />
            {language || '纯文本'}
          </span>
          <span class="code-line-count">{text.split(/\r\n?|\n/).length} 行</span>
          <div class="code-actions">
            {language !== 'mermaid' && (
              <button
                type="button"
                aria-label="代码自动换行"
                aria-pressed={wrap}
                onClick={() => setWrap(!wrap)}
              >
                换行
              </button>
            )}
            <button
              type="button"
              aria-label={copied ? '代码已复制' : '复制代码'}
              onClick={() => {
                void (async () => {
                  try {
                    await navigator.clipboard.writeText(text);
                    setCopied(true);
                    setError('');
                    clearTimeout(copyTimer.current);
                    copyTimer.current = setTimeout(() => setCopied(false), 2000);
                  } catch {
                    setError('请选中代码手动复制');
                  }
                })();
              }}
            >
              <Icon name={copied ? 'check' : 'copy'} size={14} />
              {copied ? '已复制' : '复制'}
            </button>
          </div>
        </div>
        <div class="code-content" tabindex={0} role="region" aria-label="代码内容">
          {language === 'mermaid' && html && !streaming ? (
            <div innerHTML={html} />
          ) : (
            <SourceText text={text} highlighted={streaming ? undefined : html} wrap={wrap} lineNumbers={settings.lineNumbers} />
          )}
        </div>
        {error && (
          <div class="code-copy-status" role="status">
            {error}
          </div>
        )}
      </div>
    );
  };
});
export { Media } from './MediaAttachment';
export { FileAttachment as LocalLink } from './FileAttachment';
type MathPlugins = typeof import('./math-plugins').default;
let cachedMathPlugins: MathPlugins | null = null;
let loadingMathPlugins: Promise<MathPlugins> | null = null;
function loadMathPlugins(): Promise<MathPlugins> {
  if (cachedMathPlugins) return Promise.resolve(cachedMathPlugins);
  return (loadingMathPlugins ??= import('./math-plugins').then((module) => {
    cachedMathPlugins = module.default;
    return cachedMathPlugins;
  }));
}

const baseRemarkPlugins = [remarkFileCitations, remarkGfm, remarkChemicalFormulas];
const breakRemarkPlugins = [remarkUserBreaks, remarkFileCitations, remarkGfm, remarkChemicalFormulas];
const emptyRehypePlugins: never[] = [];
const mathPluginCache = new WeakMap<
  MathPlugins,
  {
    remarkBase: unknown[];
    remarkBreak: unknown[];
    rehype: unknown[];
  }
>();
function getMathPluginLists(math: MathPlugins) {
  let entry = mathPluginCache.get(math);
  if (!entry) {
    entry = {
      remarkBase: [...baseRemarkPlugins, math.remarkMath],
      remarkBreak: [...breakRemarkPlugins, math.remarkMath],
      rehype: [[math.rehypeKatex, { throwOnError: false, strict: 'ignore', trust: false }], math.rehypeMathCopy],
    };
    mathPluginCache.set(math, entry);
  }
  return entry;
}

export default tsxComponent(function RichMessage(_props: {
  text: string;
  threadId: string;
  streaming?: boolean;
  preserveLineBreaks?: boolean;
  writingBlocks?: boolean;
  documentPath?: string;
  siblingFiles?: ReadonlyArray<SiblingAttachment>;
  resolveLocalAsset?: LocalAssetResolver;
}) {
  const mathState = shallowRef<MathPlugins | null>(cachedMathPlugins);
  const setMath = writeRef(mathState);
  const swarmAccess = useSwarmAccess();
  const readComponents = memoizeRender();
  const readSlideComponents = memoizeRender();
  const readParts = memoizeRender();
  const readRendered = memoizeRender();
  const watchMath = watchRender();
  return ({
    text,
    threadId,
    streaming = false,
    preserveLineBreaks = false,
    writingBlocks = false,
    documentPath,
    siblingFiles,
    resolveLocalAsset,
  }) => {
    const safeText = typeof text === 'string' ? text : '';
    const math = mathState.value ?? cachedMathPlugins;
    watchMath(() => {
      if (!math && /\$|\\[[(]/.test(safeText)) void loadMathPlugins().then((loaded) => setMath(loaded));
    }, [safeText, !!math]);
    const mathLists = math ? getMathPluginLists(math) : null;
    const remarkPlugins = mathLists
      ? preserveLineBreaks
        ? mathLists.remarkBreak
        : mathLists.remarkBase
      : preserveLineBreaks
        ? breakRemarkPlugins
        : baseRemarkPlugins;
    const rehypePlugins = mathLists ? mathLists.rehype : emptyRehypePlugins;
    const buildComponents = (allowCarousel: boolean): MarkdownComponents => ({
      pre: ({ children }) => <>{children}</>,
      input: ({ checked }) => (
        <span class="task-check" role="checkbox" aria-checked={!!checked} aria-disabled="true">
          {checked && <Icon name="check" size={14} />}
        </span>
      ),
      code: ({ class: className, children }) => {
        const value = String(children ?? '');
        const declared = /language-(\S+)/.exec(className ?? '')?.[1] ?? '';
        const body = value.replace(/\n$/, '');
        if (allowCarousel && declared.toLowerCase() === 'carousel') {
          const slides = splitCarouselSlides(body);
          if (slides.length > 0) {
            return <CarouselBlock slides={slides} renderSlide={renderSlide} />;
          }
        }
        const language =
          declared ||
          (value.includes('\n') && /^\s*(?:curl\s|#!.*\b(?:bash|sh)\b)/.test(value) ? 'bash' : '');
        return language || value.includes('\n') ? (
          <CodeBlock text={body} language={language} streaming={streaming} />
        ) : (
          <code>{children}</code>
        );
      },
      img: ({ src, alt }) => {
        const raw = typeof src === 'string' ? src : '';
        const resolved = resolveMarkdownAssetPath(raw, documentPath);
        return (
          <Media
            src={resolved}
            label={alt ?? '图片'}
            threadId={threadId}
            mediaType="image"
            fromDocument={documentPath}
            siblingFiles={siblingFiles}
            resolveLocalAsset={resolveLocalAsset}
          />
        );
      },
      a: ({ href, children, node }) => {
        // Linked Markdown images still open the preview, without nested interactive controls.
        if (node?.children.some((child) => child.type === 'element' && child.tagName === 'img'))
          return <>{children}</>;
        if (!href) return <span>{children}</span>;
        if (href.startsWith('sidecar://')) {
          const swarmHandler = swarmAccess.value;
          if (href.startsWith('sidecar://swarm/') && swarmHandler) {
            return (
              <button
                type="button"
                class="sidecar-pill sidecar-pill-action"
                onClick={() => swarmHandler.openSwarm()}
              >
                <Icon name="grid" size={15} />
                <span>查看 Swarm 面板</span>
              </button>
            );
          }
          return (
            <span class="sidecar-pill sidecar-pill-readonly" title="仅支持在电脑端 Antigravity 打开">
              <Icon name="grid" size={14} />
              <span>{children}</span>
              <small>桌面端面板</small>
            </span>
          );
        }
        const resolvedHref = documentPath ? resolveMarkdownAssetPath(href, documentPath) : href;
        if (/\.(mp4|webm|mov|m4v|mp3|wav|m4a|ogg|flac)(?:[?#]|$)/i.test(resolvedHref))
          return (
            <Media
              src={resolvedHref}
              label={String(children)}
              threadId={threadId}
              fromDocument={documentPath}
              siblingFiles={siblingFiles}
              resolveLocalAsset={resolveLocalAsset}
            />
          );
        return localReference(resolvedHref) ? (
          <LocalLink
            href={resolvedHref}
            threadId={threadId}
            card={!!node?.properties['data-file-citation']}
            siblingFiles={siblingFiles}
          >
            {() => <>{children}</>}
          </LocalLink>
        ) : (
          <a href={href} target="_blank" rel="noreferrer">
            {children}
          </a>
        );
      },
      p: ({ children, node }) => {
        const elements = node?.children.filter((child) => child.type !== 'text' || child.value.trim());
        const link = elements?.length === 1 ? elements[0] : undefined;
        if (link?.type === 'element' && link.tagName === 'a') {
          const rawHref = link.properties.href;
          const href =
            typeof rawHref === 'string' && documentPath
              ? resolveMarkdownAssetPath(rawHref, documentPath)
              : rawHref;
          if (typeof href === 'string' && localReference(href) && attachmentInfo(href).media === 'image') {
            const label = link.children
              .map((child) => (child.type === 'text' ? child.value : ''))
              .join('')
              .trim();
            return (
              <div class="markdown-paragraph">
                <Media
                  src={href}
                  label={label || attachmentInfo(href).name}
                  threadId={threadId}
                  mediaType="image"
                  fromDocument={documentPath}
                  siblingFiles={siblingFiles}
                  resolveLocalAsset={resolveLocalAsset}
                />
              </div>
            );
          }
        }
        return h('div', { class: 'markdown-paragraph' }, Array.isArray(children) ? children : [children]);
      },
    });
    const slideComponents = readSlideComponents<MarkdownComponents>(
      () => buildComponents(false),
      [threadId, streaming, documentPath, siblingFiles, resolveLocalAsset, swarmAccess.value],
    );
    function renderMarkdownWith(value: string, activeComponents: MarkdownComponents) {
      return renderMarkdown(markdownSource(value), {
        remarkPlugins: remarkPlugins as Parameters<typeof renderMarkdown>[1] extends { remarkPlugins?: infer R } ? R : never,
        rehypePlugins: rehypePlugins as Parameters<typeof renderMarkdown>[1] extends { rehypePlugins?: infer H } ? H : never,
        urlTransform: (url) =>
          url.startsWith('sidecar://') || localReference(url) || isBareRelativeAssetPath(url)
            ? url
            : defaultUrlTransform(url),
        components: activeComponents,
      });
    }
    function renderSlide(value: string) {
      return renderMarkdownWith(value, slideComponents);
    }
    const components = readComponents<MarkdownComponents>(
      () => buildComponents(true),
      [
        threadId,
        streaming,
        documentPath,
        siblingFiles,
        resolveLocalAsset,
        swarmAccess.value,
        remarkPlugins,
        rehypePlugins,
        slideComponents,
      ],
    );
    function renderText(value: string) {
      return renderMarkdownWith(value, components);
    }
    const parts = writingBlocks ? readParts(() => splitWritingBlocks(safeText), [safeText]) : undefined;
    const body = readRendered(
      () =>
        parts
          ? parts.map((part, index) =>
              part.kind === 'writing' ? (
                <WritingBlock key={index} block={part} renderText={renderText} />
              ) : (
                renderText(part.text)
              ),
            )
          : renderText(safeText),
      [safeText, math, preserveLineBreaks, writingBlocks, parts, components],
    );
    return (
      <div
        class="markdown"
        onClick={math ? (event) => math.copyFormulaFromEvent(event) : undefined}
        onKeydown={math ? (event) => math.copyFormulaFromEvent(event) : undefined}
      >
        {body}
      </div>
    );
  };
});
