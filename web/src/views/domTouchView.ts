import type { SlimVimEditor } from '../wasm-pkg/slimvim_wasm';

export interface DomTouchRow {
  line: number;
  text: string;
  byte_start: number;
  byte_end: number;
  utf16_start: number;
  utf16_end: number;
  pinned: boolean;
  has_selection: boolean;
}

export interface DomTouchSelectionUtf16 {
  anchor_line: number;
  anchor_col_utf16: number;
  head_line: number;
  head_col_utf16: number;
  anchor_utf16: number;
  head_utf16: number;
  is_primary: boolean;
}

export interface DomTouchSnapshot {
  revision: number;
  total_lines: number;
  scroll_line: number;
  height_rows: number;
  dirty: boolean;
  read_only: boolean;
  undo_depth: number;
  undo_node_count: number;
  can_undo: boolean;
  can_redo: boolean;
  rows: DomTouchRow[];
  selections: DomTouchSelectionUtf16[];
}

export interface DomTouchViewOptions {
  fontSizeCss?: number;
  lineHeight?: number;
  onMutate?: () => void;
  onSaveShortcut?: () => void;
}

interface DomBlock {
  startLine: number;
  endLine: number;
  nodes: HTMLElement[];
}

interface DomPoint {
  node: Node;
  offset: number;
}

export interface DomLineColOffset {
  lineOffset: number;
  utf16Col: number;
}

const BLOCK_TAGS = new Set([
  'DIV',
  'P',
  'LI',
  'PRE',
  'BLOCKQUOTE',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
]);

function isTrailingPlaceholderBr(idx: number, children: NodeListOf<ChildNode>): boolean {
  for (let i = idx + 1; i < children.length; i += 1) {
    const sibling = children[i];
    if (sibling.nodeType === Node.TEXT_NODE && (sibling.nodeValue ?? '') === '') {
      continue;
    }
    return false;
  }
  return true;
}

function walkDomNodes(
  nodes: Node[],
  targetNode?: Node,
  targetOffset?: number,
): { lines: string[]; match: DomLineColOffset | null } {
  const lines: string[] = [''];
  let match: DomLineColOffset | null = null;

  const recordMatch = (): void => {
    if (match === null) {
      match = {
        lineOffset: lines.length - 1,
        utf16Col: lines[lines.length - 1].length,
      };
    }
  };

  const appendText = (raw: string): void => {
    if (!raw.includes('\n')) {
      lines[lines.length - 1] += raw;
      return;
    }
    const parts = raw.split('\n');
    for (let i = 0; i < parts.length; i += 1) {
      if (i > 0) {
        lines.push('');
      }
      lines[lines.length - 1] += parts[i];
    }
  };

  const visitChildren = (
    list: Node[],
    parentNode: Node | null,
    insideBlock: boolean,
  ): void => {
    for (let i = 0; i < list.length; i += 1) {
      const child = list[i];
      const isElement = child.nodeType === Node.ELEMENT_NODE;
      const isBlockElement = isElement && BLOCK_TAGS.has((child as Element).tagName);

      if (isBlockElement) {
        if (i > 0 || (insideBlock && lines[lines.length - 1].length > 0)) {
          lines.push('');
        }
        if (parentNode !== null && targetNode === parentNode && targetOffset === i) {
          recordMatch();
        }
        visitChildren(Array.from(child.childNodes), child, true);
        continue;
      }

      if (parentNode !== null && targetNode === parentNode && targetOffset === i) {
        recordMatch();
      }

      if (child.nodeType === Node.TEXT_NODE) {
        const data = child.nodeValue ?? '';
        if (targetNode === child) {
          const clamped = Math.max(0, Math.min(data.length, targetOffset ?? 0));
          appendText(data.slice(0, clamped));
          recordMatch();
          appendText(data.slice(clamped));
        } else {
          appendText(data);
        }
      } else if (isElement) {
        const el = child as Element;
        if (el.tagName === 'BR') {
          const isPlaceholder =
            insideBlock && parentNode !== null && isTrailingPlaceholderBr(i, parentNode.childNodes);
          if (targetNode === el) {
            recordMatch();
          }
          if (!isPlaceholder) {
            lines.push('');
          }
        } else {
          visitChildren(Array.from(el.childNodes), el, insideBlock);
        }
      }
    }

    if (parentNode !== null && targetNode === parentNode && (targetOffset ?? 0) >= list.length) {
      recordMatch();
    }
  };

  visitChildren(nodes, null, false);
  return { lines, match };
}

export function extractLinesFromDomNodes(nodes: Node[]): string[] {
  return walkDomNodes(nodes).lines;
}

export function domPointToBlockLineCol(
  nodes: Node[],
  targetNode: Node,
  targetOffset: number,
): DomLineColOffset | null {
  return walkDomNodes(nodes, targetNode, targetOffset).match;
}

function extractRowText(rowEl: HTMLElement): string {
  return extractLinesFromDomNodes([rowEl]).join('\n');
}

function setRowContent(rowEl: HTMLElement, text: string): void {
  if (text.length === 0) {
    const br = document.createElement('br');
    rowEl.replaceChildren(br);
    return;
  }
  rowEl.textContent = text;
}

export function shouldPreferDomTouchView(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(pointer: coarse)').matches;
}

export class DomTouchView {
  readonly root: HTMLElement;
  readonly scroller: HTMLElement;
  readonly surface: HTMLElement;

  private readonly options: DomTouchViewOptions;
  private fontSizeCss: number;
  private lineHeight: number;
  private rowHeightPx: number;
  private readonly observer: MutationObserver;

  private editor: SlimVimEditor | null = null;
  private attached = false;
  private reconciling = false;
  private isComposing = false;
  private suppressScrollEvent = false;
  private ignoreNextNonCancelableUndo = false;
  private lastScrollLine = 0;

  private blocks: DomBlock[] = [];
  private rowByLine = new Map<number, HTMLElement>();
  private nodeToBlockIdx = new WeakMap<Node, number>();
  private lastSnapshot: DomTouchSnapshot | null = null;

  private readonly onBeforeInputBound: (ev: InputEvent) => void;
  private readonly onCompositionStartBound: () => void;
  private readonly onCompositionEndBound: () => void;
  private readonly onKeyDownBound: (ev: KeyboardEvent) => void;
  private readonly onBlurBound: () => void;
  private readonly onScrollBound: () => void;
  private readonly onSelectionChangeBound: () => void;
  private readonly onViewportResizeBound: () => void;

  constructor(container: HTMLElement, options: DomTouchViewOptions = {}) {
    this.root = container;
    this.options = options;
    this.fontSizeCss = options.fontSizeCss ?? 14;
    this.lineHeight = options.lineHeight ?? 1.25;
    this.rowHeightPx = Math.max(16, Math.ceil(this.fontSizeCss * this.lineHeight));

    this.scroller = document.createElement('div');
    this.scroller.className = 'dom-touch-scroller';

    this.surface = document.createElement('div');
    this.surface.className = 'dom-touch-surface';
    this.surface.contentEditable = 'true';
    this.surface.setAttribute('role', 'textbox');
    this.surface.setAttribute('aria-multiline', 'true');
    this.surface.setAttribute('autocapitalize', 'off');
    this.surface.setAttribute('autocomplete', 'off');
    this.surface.setAttribute('spellcheck', 'false');
    this.surface.style.fontSize = `${this.fontSizeCss}px`;
    this.surface.style.lineHeight = `${this.rowHeightPx}px`;
    this.surface.style.setProperty('--slimvim-row-height', `${this.rowHeightPx}px`);

    this.scroller.appendChild(this.surface);
    this.root.replaceChildren(this.scroller);

    this.observer = new MutationObserver((mutations) => {
      if (this.reconciling || !this.attached || !this.editor) {
        return;
      }
      if (this.ignoreNextNonCancelableUndo) {
        this.ignoreNextNonCancelableUndo = false;
        this.render(this.editor, { syncSelection: true, scrollToCursor: true });
        return;
      }
      if (this.isComposing) {
        return;
      }
      this.reconcileDomMutations(mutations, false);
    });

    this.onBeforeInputBound = (ev) => this.handleBeforeInput(ev);
    this.onCompositionStartBound = () => this.handleCompositionStart();
    this.onCompositionEndBound = () => this.handleCompositionEnd();
    this.onKeyDownBound = (ev) => this.handleKeyDown(ev);
    this.onBlurBound = () => this.handleBlur();
    this.onScrollBound = () => this.handleScroll();
    this.onSelectionChangeBound = () => this.handleSelectionChange();
    this.onViewportResizeBound = () => {
      if (this.attached && this.editor) {
        this.syncLayout(this.editor, true);
      }
    };
  }

  isAttached(): boolean {
    return this.attached;
  }

  getLastSnapshot(): DomTouchSnapshot | null {
    return this.lastSnapshot;
  }

  getRowHeightPx(): number {
    return this.rowHeightPx;
  }

  setTypography(fontSizeCss: number, lineHeight: number): void {
    const nextFont = Number.isFinite(fontSizeCss) && fontSizeCss > 0 ? fontSizeCss : 14;
    const nextLine = Number.isFinite(lineHeight) && lineHeight > 0 ? lineHeight : 1.25;
    const nextRowH = Math.max(16, Math.ceil(nextFont * nextLine));
    if (
      this.fontSizeCss === nextFont &&
      this.lineHeight === nextLine &&
      this.rowHeightPx === nextRowH
    ) {
      return;
    }
    this.fontSizeCss = nextFont;
    this.lineHeight = nextLine;
    this.rowHeightPx = nextRowH;
    this.surface.style.fontSize = `${this.fontSizeCss}px`;
    this.surface.style.lineHeight = `${this.rowHeightPx}px`;
    this.surface.style.setProperty('--slimvim-row-height', `${this.rowHeightPx}px`);
    if (this.attached && this.editor) {
      this.syncLayout(this.editor, false);
    }
  }

  attach(editor: SlimVimEditor): void {
    this.editor = editor;
    if (!this.attached) {
      this.attached = true;
      this.root.hidden = false;
      this.surface.addEventListener('beforeinput', this.onBeforeInputBound);
      this.surface.addEventListener('compositionstart', this.onCompositionStartBound);
      this.surface.addEventListener('compositionend', this.onCompositionEndBound);
      this.surface.addEventListener('keydown', this.onKeyDownBound);
      this.surface.addEventListener('blur', this.onBlurBound);
      this.scroller.addEventListener('scroll', this.onScrollBound, { passive: true });
      document.addEventListener('selectionchange', this.onSelectionChangeBound);
      window.addEventListener('resize', this.onViewportResizeBound);
      window.visualViewport?.addEventListener('resize', this.onViewportResizeBound);
      window.visualViewport?.addEventListener('scroll', this.onViewportResizeBound);
      this.startObserver();
    }
    this.applyThemeVars(editor);
    this.syncLayout(editor, false);
  }

  detach(): void {
    if (!this.attached) return;
    this.attached = false;
    this.isComposing = false;
    this.observer.disconnect();
    this.surface.removeEventListener('beforeinput', this.onBeforeInputBound);
    this.surface.removeEventListener('compositionstart', this.onCompositionStartBound);
    this.surface.removeEventListener('compositionend', this.onCompositionEndBound);
    this.surface.removeEventListener('keydown', this.onKeyDownBound);
    this.surface.removeEventListener('blur', this.onBlurBound);
    this.scroller.removeEventListener('scroll', this.onScrollBound);
    document.removeEventListener('selectionchange', this.onSelectionChangeBound);
    window.removeEventListener('resize', this.onViewportResizeBound);
    window.visualViewport?.removeEventListener('resize', this.onViewportResizeBound);
    window.visualViewport?.removeEventListener('scroll', this.onViewportResizeBound);
    this.editor?.set_touch_viewport_rows(0, false);
    this.root.hidden = true;
  }

  dispose(): void {
    this.detach();
    this.editor = null;
    this.rowByLine.clear();
    this.blocks = [];
    document.documentElement.style.removeProperty('--slimvim-visual-viewport-height');
  }

  focus(): void {
    this.surface.focus({ preventScroll: true });
  }

  applyThemeVars(editor: SlimVimEditor): void {
    const vars = JSON.parse(editor.theme_css_vars_json()) as Record<string, string>;
    for (const [key, value] of Object.entries(vars)) {
      this.root.style.setProperty(key, value);
      document.documentElement.style.setProperty(key, value);
    }
  }

  syncLayout(editor: SlimVimEditor, keepCursorVisible = false): void {
    this.editor = editor;
    const vv = window.visualViewport;
    if (vv) {
      document.documentElement.style.setProperty(
        '--slimvim-visual-viewport-height',
        `${Math.max(120, Math.floor(vv.height))}px`,
      );
    } else {
      document.documentElement.style.removeProperty('--slimvim-visual-viewport-height');
    }

    const viewportPx = this.scroller.clientHeight || vv?.height || window.innerHeight || 600;
    const visibleRows = Math.max(1, Math.floor(viewportPx / this.rowHeightPx));
    editor.set_touch_viewport_rows(visibleRows, keepCursorVisible);
    this.render(editor, { scrollToCursor: keepCursorVisible });
  }

  render(
    editor: SlimVimEditor,
    options: { syncSelection?: boolean; scrollToCursor?: boolean } = {},
  ): void {
    this.editor = editor;
    if (!this.attached || this.isComposing) {
      return;
    }

    const snapshot = JSON.parse(editor.dom_touch_snapshot_json()) as DomTouchSnapshot | null;
    if (!snapshot) {
      return;
    }
    this.lastSnapshot = snapshot;

    const hadSelectionInside = this.isSelectionInsideSurface();
    const primarySel = snapshot.selections.find((s) => s.is_primary) ?? snapshot.selections[0] ?? null;

    let visibleStart = snapshot.scroll_line;
    let visibleEnd = snapshot.scroll_line + 1;
    const nonPinned = snapshot.rows.filter((r) => !r.pinned);
    if (nonPinned.length > 0) {
      visibleStart = nonPinned[0].line;
      visibleEnd = nonPinned[nonPinned.length - 1].line + 1;
    }

    this.reconciling = true;
    this.observer.disconnect();
    try {
      this.surface.style.paddingTop = `${visibleStart * this.rowHeightPx}px`;
      this.surface.style.paddingBottom = `${Math.max(0, (snapshot.total_lines - visibleEnd) * this.rowHeightPx)}px`;

      const nextRowByLine = new Map<number, HTMLElement>();
      const desiredNodes: HTMLElement[] = [];

      for (const row of snapshot.rows) {
        let rowEl = this.rowByLine.get(row.line);
        if (!rowEl) {
          rowEl = document.createElement('div');
          rowEl.className = 'dom-touch-row';
          rowEl.dataset.line = String(row.line);
          setRowContent(rowEl, row.text);
        } else {
          if (rowEl.dataset.line !== String(row.line)) {
            rowEl.dataset.line = String(row.line);
          }
          if (extractRowText(rowEl) !== row.text) {
            setRowContent(rowEl, row.text);
          }
        }

        const isActiveLine = primarySel !== null && primarySel.head_line === row.line;
        rowEl.classList.toggle('is-active-line', isActiveLine);
        rowEl.dataset.pinned = row.pinned ? 'true' : 'false';
        rowEl.dataset.hasSelection = row.has_selection ? 'true' : 'false';

        if (row.pinned) {
          rowEl.style.position = 'absolute';
          rowEl.style.top = `${row.line * this.rowHeightPx}px`;
          rowEl.style.left = '10px';
          rowEl.style.right = '10px';
          rowEl.style.pointerEvents = 'none';
        } else {
          rowEl.style.position = '';
          rowEl.style.top = '';
          rowEl.style.left = '';
          rowEl.style.right = '';
          rowEl.style.pointerEvents = '';
        }

        nextRowByLine.set(row.line, rowEl);
        desiredNodes.push(rowEl);
      }

      const desiredSet = new Set<Node>(desiredNodes);
      for (const child of Array.from(this.surface.childNodes)) {
        if (!desiredSet.has(child)) {
          this.surface.removeChild(child);
        }
      }

      for (let i = 0; i < desiredNodes.length; i += 1) {
        const expected = desiredNodes[i];
        const current = this.surface.childNodes[i] ?? null;
        if (current !== expected) {
          this.surface.insertBefore(expected, current);
        }
      }

      this.rowByLine = nextRowByLine;
      this.rebuildBlocks(snapshot.rows);

      if (options.scrollToCursor && primarySel) {
        this.ensureLineVisibleInScroller(primarySel.head_line, snapshot.scroll_line);
      }

      if ((options.syncSelection || hadSelectionInside) && primarySel) {
        this.syncSelectionToDomIfDiverged(primarySel);
      }
    } finally {
      this.observer.takeRecords();
      this.reconciling = false;
      this.startObserver();
    }
  }

  private startObserver(): void {
    this.observer.observe(this.surface, {
      characterData: true,
      characterDataOldValue: true,
      childList: true,
      subtree: true,
    });
  }

  private rebuildBlocks(rows: DomTouchRow[]): void {
    this.blocks = [];
    this.nodeToBlockIdx = new WeakMap<Node, number>();

    for (const row of rows) {
      const node = this.rowByLine.get(row.line);
      if (!node) continue;

      const last = this.blocks[this.blocks.length - 1];
      if (last && row.line === last.endLine + 1) {
        last.endLine = row.line;
        last.nodes.push(node);
      } else {
        this.blocks.push({
          startLine: row.line,
          endLine: row.line,
          nodes: [node],
        });
      }
      this.nodeToBlockIdx.set(node, this.blocks.length - 1);
    }
  }

  private resolveBlockIdxForNode(node: Node | null): number | null {
    let cur: Node | null = node;
    while (cur && cur !== this.surface) {
      if (cur.parentNode === this.surface) {
        const idx = this.nodeToBlockIdx.get(cur);
        if (idx !== undefined) return idx;
        return this.resolveBlockIdxFromSiblings(cur);
      }
      cur = cur.parentNode;
    }
    return null;
  }

  private resolveBlockIdxFromSiblings(directChild: Node): number | null {
    let prev = directChild.previousSibling;
    while (prev) {
      const idx = this.nodeToBlockIdx.get(prev);
      if (idx !== undefined) return idx;
      prev = prev.previousSibling;
    }
    let next = directChild.nextSibling;
    while (next) {
      const idx = this.nodeToBlockIdx.get(next);
      if (idx !== undefined) return idx;
      next = next.nextSibling;
    }
    return this.blocks.length > 0 ? 0 : null;
  }

  private partitionSurfaceChildrenByBlock(): Node[][] {
    const perBlock: Node[][] = this.blocks.map(() => []);
    if (this.blocks.length === 0) return perBlock;

    for (const child of Array.from(this.surface.childNodes)) {
      let idx = this.nodeToBlockIdx.get(child);
      if (idx === undefined) {
        idx = this.resolveBlockIdxFromSiblings(child) ?? 0;
      }
      if (idx >= 0 && idx < perBlock.length) {
        perBlock[idx].push(child);
      }
    }
    return perBlock;
  }

  private reconcileDomMutations(mutations: MutationRecord[], isCompositionCommit: boolean): void {
    const editor = this.editor;
    if (!editor || this.blocks.length === 0) return;

    const touched = new Set<number>();
    for (const m of mutations) {
      if (m.target === this.surface) {
        for (const rem of Array.from(m.removedNodes)) {
          const idx = this.nodeToBlockIdx.get(rem);
          if (idx !== undefined) touched.add(idx);
        }
        for (const add of Array.from(m.addedNodes)) {
          const idx = this.resolveBlockIdxForNode(add);
          if (idx !== undefined && idx !== null) touched.add(idx);
        }
        if (m.previousSibling) {
          const idx = this.nodeToBlockIdx.get(m.previousSibling);
          if (idx !== undefined) touched.add(idx);
        }
        if (m.nextSibling) {
          const idx = this.nodeToBlockIdx.get(m.nextSibling);
          if (idx !== undefined) touched.add(idx);
        }
      } else {
        const idx = this.resolveBlockIdxForNode(m.target);
        if (idx !== null) touched.add(idx);
      }
    }

    if (touched.size === 0) {
      for (let i = 0; i < this.blocks.length; i += 1) {
        touched.add(i);
      }
    }

    const perBlockNodes = this.partitionSurfaceChildrenByBlock();
    const sortedBlockIndices = Array.from(touched).sort((a, b) => b - a);
    let anyChanged = false;

    for (const blockIdx of sortedBlockIndices) {
      const block = this.blocks[blockIdx];
      const nodes = perBlockNodes[blockIdx];
      if (!block || !nodes) continue;

      const newText = extractLinesFromDomNodes(nodes).join('\n');
      const changed = editor.reconcile_dom_block(
        block.startLine,
        block.endLine,
        newText,
        isCompositionCommit,
      );
      if (changed) {
        anyChanged = true;
      }
    }

    if (anyChanged || editor.is_read_only()) {
      this.render(editor, { syncSelection: true, scrollToCursor: anyChanged });
      if (anyChanged) {
        this.options.onMutate?.();
      }
    }
  }

  private handleCompositionStart(): void {
    if (!this.attached || !this.editor) return;
    const pending = this.observer.takeRecords();
    if (pending.length > 0 && !this.isComposing) {
      this.reconcileDomMutations(pending, false);
    }
    this.isComposing = true;
  }

  private handleCompositionEnd(): void {
    if (!this.attached || !this.editor) return;
    this.isComposing = false;
    const pending = this.observer.takeRecords();
    this.reconcileDomMutations(pending, true);
  }

  private handleBlur(): void {
    if (this.isComposing && this.attached && this.editor) {
      this.handleCompositionEnd();
    }
  }

  private handleBeforeInput(ev: InputEvent): void {
    const editor = this.editor;
    if (!editor || !this.attached) return;

    if (ev.inputType === 'historyUndo' || ev.inputType === 'historyRedo') {
      if (ev.cancelable) {
        ev.preventDefault();
      } else {
        this.ignoreNextNonCancelableUndo = true;
      }
      if (this.isComposing) {
        this.isComposing = false;
      }
      const intentType = ev.inputType === 'historyUndo' ? 'Undo' : 'Redo';
      const changed = editor.apply_edit_intent(JSON.stringify({ Text: intentType }));
      this.render(editor, { syncSelection: true, scrollToCursor: true });
      if (changed) {
        this.options.onMutate?.();
      }
      return;
    }

    if (editor.is_read_only() && ev.cancelable) {
      ev.preventDefault();
    }
  }

  private handleKeyDown(ev: KeyboardEvent): void {
    const editor = this.editor;
    if (!editor || !this.attached) return;

    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey) {
      const lower = ev.key.toLowerCase();
      if (lower === 's') {
        ev.preventDefault();
        this.options.onSaveShortcut?.();
        return;
      }
      if (lower === 'z') {
        ev.preventDefault();
        const intentType = ev.shiftKey ? 'Redo' : 'Undo';
        const changed = editor.apply_edit_intent(JSON.stringify({ Text: intentType }));
        this.render(editor, { syncSelection: true, scrollToCursor: true });
        if (changed) this.options.onMutate?.();
        return;
      }
      if (lower === 'y' && ev.ctrlKey && !ev.metaKey) {
        ev.preventDefault();
        const changed = editor.apply_edit_intent(JSON.stringify({ Text: 'Redo' }));
        this.render(editor, { syncSelection: true, scrollToCursor: true });
        if (changed) this.options.onMutate?.();
      }
    }
  }

  private handleScroll(): void {
    if (this.suppressScrollEvent || !this.attached || !this.editor) {
      return;
    }
    const nextScrollLine = Math.max(0, Math.floor(this.scroller.scrollTop / this.rowHeightPx));
    if (nextScrollLine === this.lastScrollLine) {
      return;
    }
    this.lastScrollLine = nextScrollLine;
    this.editor.set_scroll_line(nextScrollLine);
    this.render(this.editor, { syncSelection: false, scrollToCursor: false });
  }

  private handleSelectionChange(): void {
    if (this.reconciling || this.isComposing || !this.attached || !this.editor) {
      return;
    }
    const pending = this.observer.takeRecords();
    if (pending.length > 0) {
      this.reconcileDomMutations(pending, false);
    }

    const domSel = this.readDomSelectionLineCol();
    if (!domSel) {
      return;
    }

    const changed = this.editor.set_selections_utf16(
      domSel.anchorLine,
      domSel.anchorColUtf16,
      domSel.headLine,
      domSel.headColUtf16,
    );
    if (changed) {
      this.render(this.editor, { syncSelection: false, scrollToCursor: false });
    }
  }

  private isSelectionInsideSurface(): boolean {
    const sel = window.getSelection();
    if (!sel || sel.rangeCount === 0 || !sel.anchorNode || !sel.focusNode) {
      return false;
    }
    return this.surface.contains(sel.anchorNode) && this.surface.contains(sel.focusNode);
  }

  private readDomPointLineCol(node: Node, offset: number): { line: number; colUtf16: number } | null {
    if (node === this.surface) {
      const idx = Math.max(0, Math.min(this.surface.childNodes.length - 1, offset));
      const child = this.surface.childNodes[idx];
      if (!child) return null;
      const bIdx = this.nodeToBlockIdx.get(child) ?? this.resolveBlockIdxFromSiblings(child);
      if (bIdx === null || bIdx === undefined) return null;
      const block = this.blocks[bIdx];
      if (!block) return null;
      const lineStr = (child as HTMLElement).dataset?.line;
      const lineNum = lineStr ? Number.parseInt(lineStr, 10) : block.startLine;
      const childLen =
        child.nodeType === Node.ELEMENT_NODE
          ? extractRowText(child as HTMLElement).length
          : (child.nodeValue ?? '').length;
      return {
        line: Number.isFinite(lineNum) ? lineNum : block.startLine,
        colUtf16: offset >= this.surface.childNodes.length ? childLen : 0,
      };
    }

    const blockIdx = this.resolveBlockIdxForNode(node);
    if (blockIdx === null) return null;
    const block = this.blocks[blockIdx];
    if (!block) return null;

    const perBlock = this.partitionSurfaceChildrenByBlock();
    const blockNodes = perBlock[blockIdx] ?? block.nodes;
    const pos = domPointToBlockLineCol(blockNodes, node, offset);
    if (!pos) return null;
    return {
      line: block.startLine + pos.lineOffset,
      colUtf16: pos.utf16Col,
    };
  }

  private readDomSelectionLineCol(): {
    anchorLine: number;
    anchorColUtf16: number;
    headLine: number;
    headColUtf16: number;
  } | null {
    const sel = window.getSelection();
    if (!sel || sel.rangeCount === 0 || !sel.anchorNode || !sel.focusNode) {
      return null;
    }
    if (!this.surface.contains(sel.anchorNode) || !this.surface.contains(sel.focusNode)) {
      return null;
    }
    const anchor = this.readDomPointLineCol(sel.anchorNode, sel.anchorOffset);
    const head = this.readDomPointLineCol(sel.focusNode, sel.focusOffset);
    if (!anchor || !head) {
      return null;
    }
    return {
      anchorLine: anchor.line,
      anchorColUtf16: anchor.colUtf16,
      headLine: head.line,
      headColUtf16: head.colUtf16,
    };
  }

  private lineColToDomPoint(line: number, utf16Col: number): DomPoint | null {
    const rowEl = this.rowByLine.get(line);
    if (!rowEl) return null;

    const walker = document.createTreeWalker(rowEl, NodeFilter.SHOW_TEXT);
    let remaining = Math.max(0, utf16Col);
    let lastText: Text | null = null;
    let current = walker.nextNode() as Text | null;

    while (current) {
      lastText = current;
      const len = current.data.length;
      if (remaining <= len) {
        return { node: current, offset: remaining };
      }
      remaining -= len;
      current = walker.nextNode() as Text | null;
    }

    if (lastText) {
      return { node: lastText, offset: lastText.data.length };
    }
    return { node: rowEl, offset: 0 };
  }

  private syncSelectionToDomIfDiverged(target: DomTouchSelectionUtf16): void {
    const current = this.readDomSelectionLineCol();
    if (
      current &&
      current.anchorLine === target.anchor_line &&
      current.anchorColUtf16 === target.anchor_col_utf16 &&
      current.headLine === target.head_line &&
      current.headColUtf16 === target.head_col_utf16
    ) {
      return;
    }

    const anchorPt = this.lineColToDomPoint(target.anchor_line, target.anchor_col_utf16);
    const headPt = this.lineColToDomPoint(target.head_line, target.head_col_utf16);
    if (!anchorPt || !headPt) return;

    const sel = window.getSelection();
    if (!sel) return;

    if (typeof sel.setBaseAndExtent === 'function') {
      sel.setBaseAndExtent(anchorPt.node, anchorPt.offset, headPt.node, headPt.offset);
      return;
    }

    const range = document.createRange();
    range.setStart(anchorPt.node, anchorPt.offset);
    range.setEnd(headPt.node, headPt.offset);
    sel.removeAllRanges();
    sel.addRange(range);
  }

  private ensureLineVisibleInScroller(headLine: number, coreScrollLine: number): void {
    const viewHeight = this.scroller.clientHeight || this.rowHeightPx * 10;
    const minTop = this.scroller.scrollTop;
    const maxBottom = minTop + viewHeight;
    const targetTop = headLine * this.rowHeightPx;
    const targetBottom = targetTop + this.rowHeightPx;

    let nextScrollTop: number | null = null;
    if (targetTop < minTop || targetBottom > maxBottom) {
      nextScrollTop = coreScrollLine * this.rowHeightPx;
    }

    if (nextScrollTop !== null && Math.abs(this.scroller.scrollTop - nextScrollTop) > 1) {
      this.suppressScrollEvent = true;
      this.scroller.scrollTop = nextScrollTop;
      this.lastScrollLine = coreScrollLine;
      requestAnimationFrame(() => {
        this.suppressScrollEvent = false;
      });
    }
  }
}
