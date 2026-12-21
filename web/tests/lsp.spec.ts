import fs from 'node:fs';
import path from 'node:path';
import { test, expect } from '@playwright/test';
import { startDaemon } from './helpers';

const MOCK_LSP_SCRIPT = `
import fs from 'node:fs';

let buf = Buffer.alloc(0);

function send(msg) {
  const body = Buffer.from(JSON.stringify(msg), 'utf8');
  const header = Buffer.from('Content-Length: ' + body.length + '\\r\\n\\r\\n', 'ascii');
  process.stdout.write(Buffer.concat([header, body]));
}

function handleMessage(msg) {
  if (msg.method === 'initialize') {
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        capabilities: {
          positionEncoding: 'utf-8',
          textDocumentSync: 1,
          hoverProvider: true,
          completionProvider: {},
          definitionProvider: true
        }
      }
    });
    return;
  }

  if (msg.method === 'textDocument/didOpen') {
    const doc = msg.params.textDocument;
    if (doc.uri.endsWith('/main.rs')) {
      const lines = doc.text.split('\\n');
      const lineIdx = lines.findIndex((l) => l.includes('hel'));
      const col = lineIdx >= 0 ? lines[lineIdx].indexOf('hel') : 0;
      send({
        jsonrpc: '2.0',
        method: 'textDocument/publishDiagnostics',
        params: {
          uri: doc.uri,
          version: doc.version,
          diagnostics: [{
            range: {
              start: { line: Math.max(0, lineIdx), character: Math.max(0, col) },
              end: { line: Math.max(0, lineIdx), character: Math.max(0, col) + 3 }
            },
            severity: 1,
            message: "cannot find value 'hel'"
          }]
        }
      });
    }
    return;
  }

  if (msg.method === 'textDocument/hover') {
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        contents: { kind: 'markdown', value: 'fn helper() -> i32' }
      }
    });
    return;
  }

  if (msg.method === 'textDocument/completion') {
    const pos = msg.params.position;
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: {
        isIncomplete: false,
        items: [{
          label: 'helper()',
          detail: 'fn() -> i32',
          textEdit: {
            range: {
              start: { line: pos.line, character: Math.max(0, pos.character - 3) },
              end: { line: pos.line, character: pos.character }
            },
            newText: 'helper()'
          }
        }]
      }
    });
    return;
  }

  if (msg.method === 'textDocument/definition') {
    const uri = msg.params.textDocument.uri;
    const libUri = uri.replace(/\\/main\\.rs$/, '/lib.rs');
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: [{
        uri: libUri,
        range: {
          start: { line: 1, character: 7 },
          end: { line: 1, character: 13 }
        }
      }]
    });
  }
}

process.stdin.on('data', (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  while (true) {
    const sep = buf.indexOf('\\r\\n\\r\\n');
    if (sep === -1) break;
    const header = buf.subarray(0, sep).toString('ascii');
    const match = header.match(/Content-Length:\\s*(\\d+)/i);
    if (!match) {
      buf = buf.subarray(sep + 4);
      continue;
    }
    const len = Number(match[1]);
    const total = sep + 4 + len;
    if (buf.length < total) break;
    const body = buf.subarray(sep + 4, total).toString('utf8');
    buf = buf.subarray(total);
    handleMessage(JSON.parse(body));
  }
});
`;

test('LSP stdio bridge delivers diagnostics, hover, completion overlay, and cross-file definition E2E', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  page.on('console', (msg) => {
    if (msg.type() === 'error') consoleErrors.push(msg.text());
  });
  page.on('pageerror', (err) => pageErrors.push(err.message));

  const daemon = await startDaemon({
    fileName: 'main.rs',
    initialContent: 'fn main() {\n    let val = hel;\n}\n',
  });

  try {
    const mockLspPath = path.join(daemon.workdir, 'mock-lsp.mjs');
    const libRsPath = path.join(daemon.workdir, 'lib.rs');
    fs.writeFileSync(mockLspPath, MOCK_LSP_SCRIPT, 'utf8');
    fs.writeFileSync(libRsPath, '// lib\npub fn helper() -> i32 { 42 }\n', 'utf8');
    fs.writeFileSync(
      path.join(daemon.workdir, 'slimvim.json'),
      JSON.stringify({
        enabled_plugins: ['lsp_client'],
        plugin_settings: {
          lsp_client: {
            servers: {
              rust: {
                command: process.execPath,
                args: [mockLspPath],
              },
            },
          },
        },
      }),
      'utf8',
    );

    await page.goto(`${daemon.url}/?file=${encodeURIComponent(daemon.targetFile)}`);

    await page.waitForFunction(() => {
      const s = window.__slimvim;
      return Boolean(s && s.isReady() && s.isConnected() && s.decorations().length === 1);
    });

    const initialDecs = await page.evaluate(() => window.__slimvim!.decorations());
    expect(initialDecs[0].label).toBe("cannot find value 'hel'");
    expect(initialDecs[0].style_token).toBe('error');
    const initialText = await page.evaluate(() => window.__slimvim!.activeText());
    expect(initialText.slice(initialDecs[0].start_byte, initialDecs[0].end_byte)).toBe('hel');

    // Edit at line 0 and confirm diagnostic decoration remains anchored on 'hel'
    await page.locator('#editor-canvas').click({ position: { x: 10, y: 5 } });
    await page.keyboard.press('i');
    await page.keyboard.type('// hdr', { delay: 5 });
    await page.keyboard.press('Enter');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => window.__slimvim?.activeText().startsWith('// hdr\n'));

    const shiftedDecs = await page.evaluate(() => window.__slimvim!.decorations());
    const shiftedText = await page.evaluate(() => window.__slimvim!.activeText());
    expect(shiftedText.slice(shiftedDecs[0].start_byte, shiftedDecs[0].end_byte)).toBe('hel');

    // Trigger hover popup and verify #lsp-overlay renders it
    await page.evaluate(() => window.__slimvim!.dispatchCommand('lsp.hover'));
    await expect(page.locator('#lsp-overlay')).toBeVisible();
    await expect(page.locator('#lsp-overlay')).toContainText('Hover');
    await expect(page.locator('#lsp-overlay')).toContainText('fn helper() -> i32');

    // Escape dismisses hover overlay
    await page.keyboard.press('Escape');
    await expect(page.locator('#lsp-overlay')).toBeHidden();

    // Move cursor from line 1 ("fn main() {") down one line to ';' right after 'hel' on line 2 ("    let val = hel;")
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('End');

    // Trigger completion via Ctrl+Space and accept via Enter
    await page.keyboard.press('Control+Space');
    await expect(page.locator('#lsp-overlay')).toBeVisible();
    await expect(page.locator('#lsp-overlay')).toContainText('Completion');
    await expect(page.locator('#lsp-overlay')).toContainText('helper()');

    await page.keyboard.press('Enter');
    await expect(page.locator('#lsp-overlay')).toBeHidden();
    await page.waitForFunction(() =>
      window.__slimvim?.activeText().includes('let val = helper();'),
    );

    // Trigger go-to-definition -> switches to lib.rs and positions cursor at helper()
    await page.evaluate(() => window.__slimvim!.dispatchCommand('lsp.definition'));
    await page.waitForFunction(() => window.__slimvim?.activeUri()?.endsWith('/lib.rs'));
    const cursorByte = await page.evaluate(() => window.__slimvim!.cursorByte());
    expect(cursorByte).toBe('// lib\npub fn '.length);

    expect(consoleErrors).toEqual([]);
    expect(pageErrors).toEqual([]);
  } finally {
    await daemon.stop();
  }
});
