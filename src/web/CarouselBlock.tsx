import { shallowRef, useId, type VNodeChild } from 'vue';
import { Icon } from './Icon';
import { tsxComponent } from './tsx-component';
import './carousel-block.css';

const SWIPE_THRESHOLD_PX = 48;

export const CarouselBlock = tsxComponent(function CarouselBlock(_props: {
  slides: readonly string[];
  renderSlide: (markdown: string) => VNodeChild;
}) {
  const headingId = useId();
  const activeState = shallowRef(0);
  const gridState = shallowRef(false);
  const touchStart: { current: { x: number; y: number } | null } = { current: null };

  return ({ slides, renderSlide }) => {
    const count = slides.length;
    const current = count > 0 ? Math.min(Math.max(activeState.value, 0), count - 1) : 0;
    const grid = count > 1 && gridState.value;

    const go = (next: number) => {
      if (count <= 1) return;
      const clamped = Math.min(Math.max(next, 0), count - 1);
      activeState.value = clamped;
    };

    const onKeydown = (event: KeyboardEvent) => {
      if (grid || count <= 1 || event.altKey || event.ctrlKey || event.metaKey) return;
      const target = event.target as HTMLElement | null;
      if (
        target &&
        (target.isContentEditable ||
          ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName) ||
          target.closest('.code-content, table'))
      ) {
        return;
      }
      if (event.key === 'ArrowLeft' && current > 0) {
        event.preventDefault();
        go(current - 1);
      } else if (event.key === 'ArrowRight' && current < count - 1) {
        event.preventDefault();
        go(current + 1);
      }
    };

    const onTouchstart = (event: TouchEvent) => {
      if (grid || count <= 1 || event.touches.length !== 1) {
        touchStart.current = null;
        return;
      }
      const target = event.target as HTMLElement | null;
      if (target?.closest('.code-content, table, pre')) {
        touchStart.current = null;
        return;
      }
      const touch = event.touches[0];
      touchStart.current = { x: touch.clientX, y: touch.clientY };
    };

    const onTouchend = (event: TouchEvent) => {
      const start = touchStart.current;
      touchStart.current = null;
      if (!start || grid || count <= 1 || !event.changedTouches.length) return;
      const touch = event.changedTouches[0];
      const dx = touch.clientX - start.x;
      const dy = touch.clientY - start.y;
      if (Math.abs(dx) < SWIPE_THRESHOLD_PX || Math.abs(dx) < Math.abs(dy) * 1.5) return;
      if (dx < 0 && current < count - 1) go(current + 1);
      else if (dx > 0 && current > 0) go(current - 1);
    };

    return (
      <section
        class={`carousel-block${grid ? ' is-grid' : ''}`}
        role="region"
        aria-roledescription="carousel"
        aria-labelledby={headingId}
        tabindex={count > 1 && !grid ? 0 : undefined}
        onKeydown={onKeydown}
      >
        <header class="carousel-toolbar">
          <span id={headingId} class="carousel-title">
            <Icon name="stack" size={15} />
            <span>轮播</span>
          </span>
          <span class="carousel-counter" aria-live="polite">
            {grid ? `共 ${count} 页` : `${current + 1} / ${count}`}
          </span>
          {count > 1 && (
            <div class="carousel-actions">
              <button
                type="button"
                class="carousel-mode-toggle"
                aria-label={grid ? '切换为单页轮播' : '切换为并排对比'}
                aria-pressed={grid}
                onClick={() => {
                  gridState.value = !gridState.value;
                }}
              >
                <Icon name={grid ? 'stack' : 'grid'} size={14} />
                <span>{grid ? '单页' : '并排'}</span>
              </button>
              {!grid && (
                <>
                  <button
                    type="button"
                    class="carousel-nav-btn"
                    aria-label="上一页"
                    disabled={current <= 0}
                    onClick={() => go(current - 1)}
                  >
                    <Icon name="back" size={14} />
                  </button>
                  <button
                    type="button"
                    class="carousel-nav-btn"
                    aria-label="下一页"
                    disabled={current >= count - 1}
                    onClick={() => go(current + 1)}
                  >
                    <Icon name="chevron" size={14} />
                  </button>
                </>
              )}
            </div>
          )}
        </header>

        <div
          class={`carousel-stage${grid ? ' is-grid' : ''}`}
          onTouchstart={onTouchstart}
          onTouchend={onTouchend}
        >
          {slides.map((slide, index) => {
            const visible = grid || index === current;
            return (
              <div
                key={index}
                class={`carousel-slide${visible ? ' is-active' : ''}`}
                role="group"
                aria-roledescription="slide"
                aria-label={`第 ${index + 1} 页，共 ${count} 页`}
                hidden={!visible}
                aria-hidden={!visible ? 'true' : undefined}
              >
                {grid && <span class="carousel-slide-badge">{`${index + 1} / ${count}`}</span>}
                <div class="carousel-slide-body">{renderSlide(slide)}</div>
              </div>
            );
          })}
        </div>

        {count > 1 && !grid && (
          <nav class="carousel-footer" aria-label="轮播页码">
            <div class="carousel-dots">
              {slides.map((_, index) => {
                const isActive = index === current;
                return (
                  <button
                    key={index}
                    type="button"
                    class={`carousel-dot${isActive ? ' is-active' : ''}`}
                    aria-label={`第 ${index + 1} 页`}
                    aria-current={isActive ? 'true' : undefined}
                    onClick={() => go(index)}
                  />
                );
              })}
            </div>
          </nav>
        )}
      </section>
    );
  };
});
