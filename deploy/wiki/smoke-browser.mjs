import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { join } from 'node:path';
import { setTimeout as wait } from 'node:timers/promises';

const elementKey = 'element-6066-11e4-a52e-4f735466cecf';

function browserDriverPort(driver) {
  return new Promise((resolve, reject) => {
    const fail = () => reject(new Error('ChromeDriver did not start'));
    const timeout = setTimeout(fail, 10_000);
    timeout.unref();
    driver.once('error', fail);
    driver.once('exit', fail);
    let output = '';
    driver.stdout.on('data', (chunk) => {
      output += chunk;
      const port = output.match(/started successfully on port (\d+)/i)?.[1];
      if (port) {
        clearTimeout(timeout);
        resolve(port);
      }
    });
  });
}

async function withSignedInBrowser({ origin, workspaceId, viewId, credentials }, run) {
  assert.equal(origin.protocol, 'http:');
  assert.ok(['localhost', '127.0.0.1'].includes(origin.hostname));
  const driverPath = process.env.CHROMEWEBDRIVER
    ? join(process.env.CHROMEWEBDRIVER, 'chromedriver')
    : 'chromedriver';
  const driver = spawn(driverPath, ['--port=0', '--allowed-ips=127.0.0.1'], {
    stdio: ['ignore', 'pipe', 'ignore'],
  });

  let closeSession;
  try {
    const driverUrl = `http://127.0.0.1:${await browserDriverPort(driver)}`;
    async function command(method, path, body) {
      const response = await fetch(new URL(path, driverUrl), {
        method,
        ...(body !== undefined && {
          headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
        }),
        signal: AbortSignal.timeout(40_000),
      });
      const { value } = await response.json();
      // Driver messages may include input or URLs from the browser session.
      assert.ok(response.ok, `Browser command ${method} ${path.replace(/\/session\/[^/]+/, '/session/id')} failed (${response.status})`);
      return value;
    }

    const { sessionId } = await command('POST', '/session', {
      capabilities: {
        alwaysMatch: {
          browserName: 'chrome',
          'goog:chromeOptions': {
            args: ['--headless', '--disable-dev-shm-usage', '--window-size=1280,900'],
          },
        },
      },
    });
    assert.ok(sessionId, 'ChromeDriver did not return a session');
    const session = (method, path, body) => command(method, `/session/${sessionId}${path}`, body);
    closeSession = () => session('DELETE', '');
    await session('POST', '/timeouts', { implicit: 25_000, pageLoad: 25_000 });

    async function find(selector) {
      const element = await session('POST', '/element', { using: 'css selector', value: selector });
      assert.ok(element?.[elementKey], `The browser fixture is missing ${selector}`);
      return `/element/${element[elementKey]}`;
    }

    const documentUrl = new URL(`/app/${workspaceId}/${viewId}`, origin);
    const login = new URL('/login', origin);
    login.search = new URLSearchParams({
      action: 'enterPassword', email: credentials.email, redirectTo: documentUrl.href,
    });
    await session('POST', '/url', { url: login.href });
    const passwordInput = await find('input[type="password"]');
    await session('POST', `${passwordInput}/value`, { text: `${credentials.password}\uE007` });

    await run({ session, find, documentUrl });
  } finally {
    try {
      await closeSession?.();
    } finally {
      driver.kill();
    }
  }
}

export async function verifyEditorInBrowser({ savedText, verifySaved, ...browser }) {
  await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
    const { viewId } = browser;
    const editor = await find(`#editor-${viewId}[contenteditable="true"]`);
    assert.equal(new URL(await session('GET', '/url')).pathname, documentUrl.pathname);
    let text = await session('GET', `${editor}/text`);
    for (let attempt = 0; attempt < 32 && !text.includes(savedText); attempt += 1) {
      await wait(250);
      text = await session('GET', `${editor}/text`);
    }
    assert.ok(text.includes(savedText), 'The named member did not see the saved text inside the editor');

    const browserText = 'Browser verifies editor input.';
    await session('POST', `${editor}/value`, { text: browserText });
    const edited = await session('GET', `${editor}/text`);
    assert.ok(edited.includes(browserText), 'The real editor did not accept keyboard input');
    assert.ok(await verifySaved(browserText), 'The browser edit did not reach the saved document');

    // This disposable browser session must lose its refresh grant when the user signs out.
    const refreshToken = await session('POST', '/execute/sync', {
      script: 'return JSON.parse(localStorage.getItem("token"))?.refresh_token;', args: [],
    });
    assert.equal(typeof refreshToken, 'string');
    const menu = await find('[data-testid="workspace-menu"]');
    await session('POST', `${menu}/click`, {});
    const signOut = await find('[data-testid="workspace-sign-out"]');
    await session('POST', `${signOut}/click`, {});
    for (let attempt = 0; attempt < 50; attempt += 1) {
      if (new URL(await session('GET', '/url')).pathname === '/login') break;
      await wait(200);
    }
    assert.equal(new URL(await session('GET', '/url')).pathname, '/login', 'Explicit sign-out did not return to login');
    assert.equal(await session('POST', '/execute/sync', {
      script: 'return localStorage.getItem("token") === null;', args: [],
    }), true);
    const expired = await fetch(new URL('/gotrue/token?grant_type=refresh_token', browser.origin), {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ refresh_token: refreshToken }), redirect: 'error', signal: AbortSignal.timeout(10000),
    });
    assert.equal(expired.status, 400, 'The signed-out browser could still refresh');
    assert.equal((await expired.json()).error, 'invalid_grant');
  });
}

export async function verifyDatabaseRowsInBrowser({ waitForNewRow, verifyRow, documentIdForRow, ...browser }) {
  await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
    async function click(selector) {
      await session('POST', `${await find(selector)}/click`, {});
    }

    async function hover(element) {
      await session('POST', '/actions', {
        actions: [{
          type: 'pointer', id: 'mouse', parameters: { pointerType: 'mouse' },
          actions: [{ type: 'pointerMove', duration: 150, x: 0, y: 0,
            origin: { [elementKey]: element.split('/').pop() } }],
        }],
      });
    }

    const newRowButton = '[data-testid="database-new-row"]';
    await click(newRowButton);
    assert.equal(new URL(await session('GET', '/url')).pathname, documentUrl.pathname);
    const rowId = await waitForNewRow();
    const row = `[data-row-id="${rowId}"]`;
    await hover(await find(row));
    await click(`${row} [data-testid="database-open-row"]`);

    const title = await find('[role="dialog"] textarea[placeholder="Untitled"]:not([readonly])');
    const rowTitle = 'Wiki browser row title';
    await session('POST', `${title}/value`, { text: rowTitle });
    const documentId = documentIdForRow(rowId);
    const rowEditor = await find(`#editor-${documentId}[contenteditable="true"]`);
    const rowDocumentText = 'The named member saved this row document.';
    await session('POST', `${rowEditor}/value`, { text: rowDocumentText });
    assert.ok((await session('GET', `${rowEditor}/text`)).includes(rowDocumentText));
    await verifyRow(rowId, rowTitle, rowDocumentText);

    await session('POST', `${title}/value`, { text: '\uE00C' });
    for (let attempt = 0; attempt < 20; attempt += 1) {
      const dialogOpen = await session('POST', '/execute/sync', {
        script: 'return Boolean(document.querySelector(\'[role="dialog"]\'))', args: [],
      });
      if (!dialogOpen) break;
      await wait(100);
    }

    // Keep a later row to prove Duplicate inserts after its source instead of appending.
    await click(newRowButton);
    assert.notEqual(await waitForNewRow(), rowId);
    await hover(await find(row));
    await click(`${row} [data-testid="database-row-menu"]`);
    await click('[data-testid="database-duplicate-row"]');
    const duplicateId = await waitForNewRow(rowId);
    assert.notEqual(duplicateId, rowId);
    await verifyRow(duplicateId, rowTitle);
  });
}
