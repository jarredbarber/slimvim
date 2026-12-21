export interface CanvasRectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface WheelStep {
  deltaRows: number;
  deltaCols: number;
}

function readDevicePixelRatio(): number {
  return typeof window !== 'undefined' ? window.devicePixelRatio || 1 : 1;
}

/**
 * Caches canvas bounding rect (`left`, `top`, `width`, `height`) across
 * `ResizeObserver` and viewport `resize`/`scroll` events so pointer/wheel
 * handlers convert client coordinates to physical canvas pixels without
 * forcing synchronous layout on every move event.
 */
export class CanvasMetricsCache {
  private readonly canvas: HTMLCanvasElement;
  private metrics: CanvasRectLike | null = null;
  private dirty = false;
  private resizeObserver: ResizeObserver | null = null;
  private readonly boundVisualViewport: VisualViewport | null;
  private disposed = false;

  constructor(canvas: HTMLCanvasElement) {
    this.canvas = canvas;
    this.refresh();

    if (
      typeof ResizeObserver === 'function' &&
      typeof Element !== 'undefined' &&
      canvas instanceof Element
    ) {
      this.resizeObserver = new ResizeObserver(() => {
        if (!this.disposed) {
          this.refresh();
        }
      });
      this.resizeObserver.observe(canvas);
    }

    this.boundVisualViewport =
      typeof window !== 'undefined' ? (window.visualViewport ?? null) : null;
    this.boundVisualViewport?.addEventListener('resize', this.handleViewportChange);
    this.boundVisualViewport?.addEventListener('scroll', this.handleViewportChange);
    if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
      window.addEventListener('resize', this.handleViewportChange, { passive: true });
      window.addEventListener('scroll', this.handleViewportChange, {
        passive: true,
        capture: true,
      });
    }
  }

  private handleViewportChange = (): void => {
    if (!this.disposed) {
      this.dirty = true;
    }
  };

  update(rect: CanvasRectLike): void {
    this.dirty = false;
    if (rect.width > 0 && rect.height > 0) {
      this.metrics = {
        left: rect.left,
        top: rect.top,
        width: rect.width,
        height: rect.height,
      };
    } else {
      this.metrics = null;
    }
  }

  refresh(): CanvasRectLike | null {
    const rect = this.canvas.getBoundingClientRect();
    this.update(rect);
    return this.metrics;
  }

  toCanvasPx(clientX: number, clientY: number): { xPx: number; yPx: number } {
    let m = this.metrics;
    if (!m || this.dirty || m.width <= 0 || m.height <= 0) {
      m = this.refresh();
    }
    if (!m || m.width <= 0 || m.height <= 0) {
      const dpr = readDevicePixelRatio();
      return { xPx: clientX * dpr, yPx: clientY * dpr };
    }
    const scaleX = this.canvas.width / m.width;
    const scaleY = this.canvas.height / m.height;
    return {
      xPx: (clientX - m.left) * scaleX,
      yPx: (clientY - m.top) * scaleY,
    };
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
    this.boundVisualViewport?.removeEventListener('resize', this.handleViewportChange);
    this.boundVisualViewport?.removeEventListener('scroll', this.handleViewportChange);
    if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
      window.removeEventListener('resize', this.handleViewportChange);
      window.removeEventListener('scroll', this.handleViewportChange, { capture: true });
    }
    this.metrics = null;
  }
}

/**
 * Accumulates fractional trackpad/wheel pixel deltas into discrete row/column scroll steps.
 */
export class WheelAccumulator {
  private readonly stepPx: number;
  private accumY = 0;
  private accumX = 0;

  constructor(stepPx = 24) {
    this.stepPx = Math.max(8, stepPx);
  }

  consume(deltaY: number, deltaX: number, deltaMode: number): WheelStep {
    if (deltaY === 0 && deltaX === 0) {
      return { deltaRows: 0, deltaCols: 0 };
    }
    const scale = deltaMode === 1 ? this.stepPx : deltaMode === 2 ? this.stepPx * 8 : 1;
    const dy = deltaY * scale;
    const dx = deltaX * scale;

    if (dy !== 0 && this.accumY !== 0 && Math.sign(dy) !== Math.sign(this.accumY)) {
      this.accumY = 0;
    }
    if (dx !== 0 && this.accumX !== 0 && Math.sign(dx) !== Math.sign(this.accumX)) {
      this.accumX = 0;
    }

    this.accumY += dy;
    this.accumX += dx;

    let deltaRows = 0;
    while (Math.abs(this.accumY) >= this.stepPx && Math.abs(deltaRows) < 24) {
      if (this.accumY > 0) {
        deltaRows += 1;
        this.accumY -= this.stepPx;
      } else {
        deltaRows -= 1;
        this.accumY += this.stepPx;
      }
    }
    if (Math.abs(deltaRows) >= 24) {
      this.accumY = 0;
    }

    let deltaCols = 0;
    while (Math.abs(this.accumX) >= this.stepPx && Math.abs(deltaCols) < 24) {
      if (this.accumX > 0) {
        deltaCols += 1;
        this.accumX -= this.stepPx;
      } else {
        deltaCols -= 1;
        this.accumX += this.stepPx;
      }
    }
    if (Math.abs(deltaCols) >= 24) {
      this.accumX = 0;
    }

    return { deltaRows, deltaCols };
  }
}

function trySetPointerCapture(target: Element, pointerId: number): void {
  try {
    target.setPointerCapture?.(pointerId);
  } catch {
    // Synthetic events in tests may lack an active browser pointerId
  }
}

function tryReleasePointerCapture(target: Element, pointerId: number): void {
  try {
    if (target.hasPointerCapture?.(pointerId)) {
      target.releasePointerCapture(pointerId);
    }
  } catch {
    // Ignore synthetic pointerId cleanup
  }
}

export interface MouseControllerOptions {
  canvas: HTMLCanvasElement;
  metricsCache?: CanvasMetricsCache;
  wheelStepPx?: number;
  onPointerDown: (
    xPx: number,
    yPx: number,
    button: number,
    shift: boolean,
    ctrl: boolean,
    alt: boolean,
  ) => void;
  onPointerMove: (xPx: number, yPx: number) => void;
  onPointerUp: (xPx: number, yPx: number) => void;
  onWheel: (xPx: number, yPx: number, deltaRows: number, deltaCols: number) => void;
  onFocusEditor?: () => void;
}

interface PendingDragSample {
  clientX: number;
  clientY: number;
}

/**
 * Handles desktop pointer clicks, rAF-coalesced drags, wheel scrolling,
 * and contextmenu suppression on the WebGL2 editor canvas.
 */
export class MouseController {
  private readonly canvas: HTMLCanvasElement;
  private readonly metricsCache: CanvasMetricsCache;
  private readonly ownsMetricsCache: boolean;
  private readonly wheel: WheelAccumulator;
  private readonly options: MouseControllerOptions;

  private disposed = false;
  private activePointerId: number | null = null;
  private pendingDrag: PendingDragSample | null = null;
  private dragRafId: number | null = null;

  constructor(options: MouseControllerOptions) {
    this.canvas = options.canvas;
    this.options = options;
    this.ownsMetricsCache = options.metricsCache === undefined;
    this.metricsCache = options.metricsCache ?? new CanvasMetricsCache(options.canvas);
    this.wheel = new WheelAccumulator(options.wheelStepPx ?? 24);

    this.canvas.addEventListener('pointerdown', this.handlePointerDown);
    this.canvas.addEventListener('pointermove', this.handlePointerMove);
    this.canvas.addEventListener('pointerup', this.handlePointerUp);
    this.canvas.addEventListener('pointercancel', this.handlePointerUp);
    this.canvas.addEventListener('wheel', this.handleWheel, { passive: false });
    this.canvas.addEventListener('contextmenu', this.handleContextMenu);
  }

  private cancelDragFrame(): void {
    if (this.dragRafId !== null) {
      if (typeof globalThis.cancelAnimationFrame === 'function') {
        globalThis.cancelAnimationFrame(this.dragRafId);
      }
      this.dragRafId = null;
    }
  }

  private flushPendingDrag(): void {
    this.cancelDragFrame();
    const pending = this.pendingDrag;
    this.pendingDrag = null;
    if (this.disposed || this.activePointerId === null || !pending) {
      return;
    }
    const { xPx, yPx } = this.metricsCache.toCanvasPx(pending.clientX, pending.clientY);
    this.options.onPointerMove(xPx, yPx);
  }

  private focusEditor(): void {
    if (this.options.onFocusEditor) {
      this.options.onFocusEditor();
    } else {
      this.canvas.focus();
    }
  }

  private handlePointerDown = (e: PointerEvent): void => {
    if (this.disposed || e.pointerType === 'touch') return;
    this.focusEditor();
    e.preventDefault();
    trySetPointerCapture(this.canvas, e.pointerId);

    this.cancelDragFrame();
    this.pendingDrag = null;
    this.activePointerId = e.pointerId;
    const { xPx, yPx } = this.metricsCache.toCanvasPx(e.clientX, e.clientY);
    this.options.onPointerDown(xPx, yPx, e.button, e.shiftKey, e.ctrlKey, e.altKey);
  };

  private handlePointerMove = (e: PointerEvent): void => {
    if (this.disposed || e.pointerType === 'touch') return;
    if (this.activePointerId === null || e.pointerId !== this.activePointerId) {
      return;
    }
    this.pendingDrag = { clientX: e.clientX, clientY: e.clientY };
    if (typeof globalThis.requestAnimationFrame === 'function') {
      if (this.dragRafId === null) {
        this.dragRafId = globalThis.requestAnimationFrame(() => {
          this.dragRafId = null;
          this.flushPendingDrag();
        });
      }
      return;
    }
    this.flushPendingDrag();
  };

  private handlePointerUp = (e: PointerEvent): void => {
    if (this.disposed || e.pointerType === 'touch') return;
    if (this.activePointerId === null || e.pointerId !== this.activePointerId) {
      return;
    }
    this.flushPendingDrag();
    this.activePointerId = null;
    tryReleasePointerCapture(this.canvas, e.pointerId);
    const { xPx, yPx } = this.metricsCache.toCanvasPx(e.clientX, e.clientY);
    this.options.onPointerUp(xPx, yPx);
  };

  private handleWheel = (e: WheelEvent): void => {
    if (this.disposed) return;
    e.preventDefault();
    const step = this.wheel.consume(e.deltaY, e.deltaX, e.deltaMode);
    if (step.deltaRows === 0 && step.deltaCols === 0) return;
    const { xPx, yPx } = this.metricsCache.toCanvasPx(e.clientX, e.clientY);
    this.options.onWheel(xPx, yPx, step.deltaRows, step.deltaCols);
  };

  private handleContextMenu = (e: MouseEvent): void => {
    if (!this.disposed) {
      e.preventDefault();
    }
  };

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.cancelDragFrame();
    this.pendingDrag = null;
    this.activePointerId = null;
    if (this.ownsMetricsCache) {
      this.metricsCache.dispose();
    }
    this.canvas.removeEventListener('pointerdown', this.handlePointerDown);
    this.canvas.removeEventListener('pointermove', this.handlePointerMove);
    this.canvas.removeEventListener('pointerup', this.handlePointerUp);
    this.canvas.removeEventListener('pointercancel', this.handlePointerUp);
    this.canvas.removeEventListener('wheel', this.handleWheel);
    this.canvas.removeEventListener('contextmenu', this.handleContextMenu);
  }
}
