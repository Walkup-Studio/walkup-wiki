import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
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

export async function withSignedInBrowser({ origin, workspaceId, viewId, canonicalPath, credentials, beforeSignIn }, run) {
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
    async function command(method, path, body, label) {
      const response = await fetch(new URL(path, driverUrl), {
        method,
        ...(body !== undefined && {
          headers: { 'content-type': 'application/json' }, body: JSON.stringify(body),
        }),
        signal: AbortSignal.timeout(40_000),
      });
      const { value } = await response.json();
      // Driver messages may include input or URLs from the browser session.
      const operation = label || `command ${method} ${path.replace(/\/session\/[^/]+/, '/session/id')}`;
      const reason = value?.error === 'no such element' ? ', no such element' : '';
      assert.ok(response.ok, `Browser ${operation} failed (${response.status}${reason})`);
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
    const session = (method, path, body, label) => command(method, `/session/${sessionId}${path}`, body, label);
    closeSession = () => session('DELETE', '');
    await session('POST', '/timeouts', { implicit: 25_000, pageLoad: 25_000 });

    async function find(selector, using = 'css selector') {
      const element = await session('POST', '/element', { using, value: selector }, `locating ${selector}`);
      assert.ok(element?.[elementKey], `The browser fixture is missing ${selector}`);
      return `/element/${element[elementKey]}`;
    }

    const legacyDocumentUrl = new URL(`/app/${workspaceId}/${viewId}`, origin);
    const documentUrl = new URL(canonicalPath, origin);
    await beforeSignIn?.({ session, find, origin });
    const login = new URL('/login', origin);
    login.search = new URLSearchParams({
      action: 'enterPassword', email: credentials.email, redirectTo: legacyDocumentUrl.href,
    });
    await session('POST', '/url', { url: login.href });
    const passwordInput = await find('input[type="password"]');
    await session('POST', `${passwordInput}/value`, { text: `${credentials.password}\uE007` });

    await run({ session, find, documentUrl, legacyDocumentUrl });
  } finally {
    try {
      await closeSession?.();
    } finally {
      driver.kill();
    }
  }
}

async function expectBrowserUrl(session, expectedUrl, message) {
  for (let attempt = 0; attempt < 50; attempt += 1) {
    if (await session('GET', '/url') === expectedUrl.href) return;
    await wait(200);
  }
  assert.fail(message);
}

async function verifySignInBranding({ session, find, origin }) {
  await session('POST', '/url', { url: new URL('/login', origin).href });
  await find('#root input, #root button');
  assert.equal(await session('GET', '/title'), 'Walkup Wiki');
  assert.ok(await session('POST', '/execute/sync', {
    script: "return document.body.innerText.includes('Walkup Wiki');", args: [],
  }), 'The sign-in screen does not display Walkup Wiki');
  assert.equal(await session('POST', '/execute/sync', {
    script: `const values = [document.body.innerText];
      for (const element of document.querySelectorAll(
        'head meta[content], head link[rel="canonical"], head link[rel~="icon"], body a[href], body img[alt]'
      )) {
        values.push(element.getAttribute('content'), element.getAttribute('href'), element.getAttribute('alt'));
      }
      return values.some(value => /appflowy/i.test(value));`,
    args: [],
  }), false, 'Vendor branding remains on the sign-in screen or in its metadata');
}

export async function verifyWikiInBrowser({ documentName, parent, ...browser }) {
  await withSignedInBrowser({ ...browser, beforeSignIn: verifySignInBranding }, async ({
    session, find, documentUrl, legacyDocumentUrl,
  }) => {
    const editorSelector = `#editor-${browser.viewId}[contenteditable="true"]`;
    await expectBrowserUrl(session, documentUrl, 'The UUID bookmark did not become the readable document URL');
    await find(editorSelector);
    let title = await session('GET', '/title');
    for (let attempt = 0; attempt < 20 && !title.includes(documentName); attempt += 1) {
      await wait(250);
      title = await session('GET', '/title');
    }
    assert.ok(title.includes(documentName), 'The Wiki did not set the open document title');
    assert.match(title, /Walkup Wiki/);
    assert.doesNotMatch(title, /appflowy/i);

    const bookmarked = new URL(documentUrl);
    bookmarked.searchParams.set('wiki-smoke', 'bookmark');
    bookmarked.hash = 'wiki-smoke';
    await session('POST', '/url', { url: bookmarked.href });
    await expectBrowserUrl(session, bookmarked, 'Opening a readable bookmark changed its query or fragment');
    await find(editorSelector);
    await session('POST', '/refresh', {});
    await expectBrowserUrl(session, bookmarked, 'Refreshing a readable bookmark changed its destination');
    await find(editorSelector);

    const parentCrumb = await findVisibleText(session, '.wiki-top-bar span', parent.name.trim(),
      'The document’s parent breadcrumb was unavailable');
    await session('POST', `${parentCrumb}/click`, {});
    const parentUrl = new URL(parent.path, browser.origin);
    const parentEditor = `#editor-${parent.viewId}[contenteditable="true"]`;
    await expectBrowserUrl(session, parentUrl, 'The parent breadcrumb did not open its readable URL');
    await find(parentEditor);
    await session('POST', '/back', {});
    await expectBrowserUrl(session, bookmarked, 'Back did not restore the readable bookmark');
    await find(editorSelector);
    await session('POST', '/forward', {});
    await expectBrowserUrl(session, parentUrl, 'Forward did not restore the readable parent page');
    await find(parentEditor);

    for (const action of ['change_plan', 'upgrade_ai_max']) {
      const oldLink = new URL(legacyDocumentUrl);
      oldLink.searchParams.set('action', action);
      const expected = new URL(documentUrl);
      expected.search = oldLink.search;
      await session('POST', '/url', { url: oldLink.href });
      await expectBrowserUrl(session, expected, 'A legacy plan link did not resolve to its readable document URL');
      await find(editorSelector);

      const workspaceMenu = await find('[data-testid="workspace-menu"]');
      await session('POST', `${workspaceMenu}/click`, {});
      await find('[data-testid="workspace-sign-out"]');
      assert.ok(await session('POST', '/execute/sync', {
        script: `const [selector] = arguments;
          const editor = document.querySelector(selector);
          const dialog = [...document.querySelectorAll('[role="dialog"]')]
            .some(element => element.getClientRects().length > 0);
          return editor && !editor.closest('[aria-hidden="true"]') && !dialog;`,
        args: [editorSelector],
      }), `The legacy ${action} link opened a modal or hid the editor`);
      assert.equal(await session('POST', '/execute/sync', {
        script: `const menu = document.querySelector('[data-testid="workspace-sign-out"]').closest('[role="menu"]');
          return [...menu.querySelectorAll('[role^="menuitem"]')]
            .some(item => /appflowy|upgrade|compare plans|ai max|billing/i.test(item.innerText));`,
        args: [],
      }), false, 'The workspace owner menu still shows a sales entry');
      assert.equal(await session('POST', '/execute/sync', {
        script: `return Boolean(document.querySelector('[title="Templates"], [aria-label="Templates"]'));`,
        args: [],
      }), false, 'The workspace still links to the vendor template marketplace');
    }

    const accountSettings = await findVisibleText(session, '[role="menuitem"]', 'Account settings',
      'Account settings was unavailable in the workspace menu');
    await session('POST', `${accountSettings}/click`, {});
    const accountDialog = '[role="dialog"][data-slot="dialog-content"][data-state="open"]';
    const closeSettings = await find(`${accountDialog}:focus-within > button`);
    await find('[data-testid="workspace-menu"][aria-expanded="false"]');
    await session('POST', `${closeSettings}/click`, {});
    await find('[data-testid="workspace-menu"][aria-expanded="false"]:focus');

    const search = await findVisibleText(session, '[data-slot="tooltip-trigger"]', 'Search',
      'The sidebar Search control was unavailable after closing Account settings');
    await session('POST', `${search}/click`, {});
    await find('.MuiDialog-root [role="dialog"] input:focus');
  });
}

export async function verifyDirectoryInBrowser(browser, replaceSnapshot) {
  await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
    await expectBrowserUrl(session, documentUrl, 'The signed-in Wiki document did not open');
    async function click(testId) {
      const element = await find(`[data-testid="${testId}"]`);
      await session('POST', `${element}/click`, {});
    }
    await find(`#editor-${browser.viewId}[contenteditable="true"]`);
    await click('workspace-menu');
    await click('wiki-admin-menu');
    await click('wiki-admin-directory');
    await find('[data-testid="wiki-directory-dialog"]');
    await find('[data-testid="wiki-directory-synced-at"]');
    const rows = '[data-testid="wiki-directory-row"] *';
    await findVisibleText(session, rows, 'Casey Example', 'The active account did not render');
    await findVisibleText(session, rows, 'Suspended', 'The suspended status did not render');
    await replaceSnapshot();
    await click('wiki-directory-refresh');
    await findVisibleText(session, rows, 'Casey Renamed', 'Refresh did not read the new snapshot');
    const deepLink = new URL(documentUrl);
    deepLink.searchParams.set('wikiAdmin', 'directory');
    await session('POST', '/url', { url: deepLink.href });
    await find('[data-testid="wiki-directory-dialog"]');
    await findVisibleText(session, rows, 'Casey Renamed', 'The owner deep link did not reopen the roster');
  });
}

async function browserCanReadAttachment(session, asset) {
  return session('POST', '/execute/async', {
    script: `const [path, done] = arguments;
      fetch(path, { credentials: 'same-origin', cache: 'no-store', redirect: 'error' })
        .then(response => done(response.ok && response.headers.get('content-type') === 'image/jpeg'))
        .catch(() => done(false));`,
    args: [asset],
  });
}

async function verifyCallbackReturn({
  session, find, documentUrl, destinationUrl, browser, asset, savedText, previousGrant = null,
}) {
  if (!previousGrant) {
    assert.equal(await browserCanReadAttachment(session, asset), false, 'A prior attachment session survived sign-out');
  }
  const issued = await fetch(new URL('/gotrue/token?grant_type=password', browser.origin), {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify(browser.credentials), redirect: 'error', signal: AbortSignal.timeout(10000),
  });
  assert.equal(issued.status, 200, 'GoTrue did not issue the dedicated callback fixture');
  const grant = await issued.json();
  assert.ok(grant.access_token && grant.refresh_token && grant.user?.id, 'Incomplete callback fixture');

  // A real OAuth click saves the local destination before leaving for the provider.
  const destination = new URL(destinationUrl);
  destination.searchParams.set('wiki-smoke', 'callback');
  destination.hash = 'wiki-smoke';
  const expected = new URL(documentUrl);
  expected.search = destination.search;
  expected.hash = destination.hash;
  await session('POST', '/execute/sync', {
    script: 'localStorage.setItem("redirectTo", arguments[0]);', args: [destination.href],
  });
  const callback = new URL('/auth/callback', browser.origin);
  callback.hash = new URLSearchParams({
    access_token: grant.access_token, refresh_token: grant.refresh_token,
    token_type: 'bearer', expires_in: String(grant.expires_in),
  }).toString();
  await session('POST', '/url', { url: callback.href });
  await expectBrowserUrl(session, expected, 'The callback did not open the readable destination with its query and fragment');
  const editor = await find(`#editor-${browser.viewId}[contenteditable="true"]`);
  // Assertions never print the current URL or a token-bearing response.
  assert.ok(await session('POST', '/execute/sync', {
    script: `const [destination, userId, oldGrant] = arguments;
      const token = JSON.parse(localStorage.getItem('token') || 'null');
      return location.href === destination && localStorage.getItem('redirectTo') === null &&
        token?.user?.id === userId && Boolean(token.access_token && token.refresh_token) &&
        token.refresh_token !== oldGrant && token.expires_at > Date.now() / 1000 &&
        performance.getEntriesByType('navigation')[0]?.type === 'navigate';`,
    args: [expected.href, grant.user.id, previousGrant],
  }), 'The callback did not return to the saved document with a refreshed session');
  let body = await session('GET', `${editor}/text`);
  for (let attempt = 0; attempt < 32 && !body.includes(savedText); attempt += 1) {
    await wait(250);
    body = await session('GET', `${editor}/text`);
  }
  assert.ok(body.includes(savedText), 'The callback did not render the saved editor body on first navigation');
  assert.equal(await browserCanReadAttachment(session, asset), true, 'The callback session could not read the protected attachment');
}

export async function verifyEditorInBrowser({ savedText, verifySaved, asset, ...browser }) {
  await withSignedInBrowser(browser, async ({ session, find, documentUrl, legacyDocumentUrl }) => {
    const { viewId } = browser;
    await expectBrowserUrl(session, documentUrl, 'The named member’s UUID bookmark did not become a readable URL');
    const editor = await find(`#editor-${viewId}[contenteditable="true"]`);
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
    await verifyCallbackReturn({
      session, find, documentUrl, destinationUrl: legacyDocumentUrl, browser, asset, savedText: browserText,
    });

    const forcedLogin = new URL('/login', browser.origin);
    forcedLogin.search = new URLSearchParams({ force: 'true', redirectTo: documentUrl.href });
    await session('POST', '/url', { url: forcedLogin.href });
    await find('#root button');
    const previousGrant = await session('POST', '/execute/sync', {
      script: `if (location.href !== arguments[0]) return null;
        const token = JSON.parse(localStorage.getItem('token') || 'null');
        return token?.expires_at > Date.now() / 1000 ? token.refresh_token : null;`,
      args: [forcedLogin.href],
    });
    assert.ok(previousGrant, 'Forced sign-in did not keep the prior grant active on the login screen');
    await verifyCallbackReturn({
      session, find, documentUrl, destinationUrl: documentUrl, browser, asset, savedText: browserText, previousGrant,
    });
  });
}

async function hover(session, element, { fromViewportCorner = false } = {}) {
  const actions = [];
  if (fromViewportCorner) {
    actions.push({ type: 'pointerMove', origin: 'viewport', duration: 0, x: 1, y: 1 });
  }
  actions.push({
    type: 'pointerMove', duration: 150, x: 0, y: 0, origin: { [elementKey]: element.split('/').pop() },
  });
  await session('POST', '/actions', {
    actions: [{
      type: 'pointer', id: 'mouse', parameters: { pointerType: 'mouse' },
      actions,
    }],
  });
}

async function followBrowserLink(session, element, expected, message) {
  const initial = new Set(await session('GET', '/window/handles'));
  await session('POST', `${element}/click`, {});
  let switched = false;
  for (let attempt = 0; attempt < 80; attempt += 1) {
    if (!switched) {
      const handles = await session('GET', '/window/handles');
      const opened = handles.find(handle => !initial.has(handle));
      if (opened) {
        await session('POST', '/window', { handle: opened });
        switched = true;
      }
    }
    if (await session('GET', '/url') === expected.href) return;
    await wait(250);
  }
  assert.fail(message);
}

async function findVisibleText(session, selector, expected, message) {
  for (let attempt = 0; attempt < 80; attempt += 1) {
    const element = await session('POST', '/execute/sync', {
      script: `const [selector, expected] = arguments;
        return [...document.querySelectorAll(selector)].find(element =>
          element.getClientRects().length > 0 && element.innerText.trim() === expected
        ) ?? null;`,
      args: [selector, expected],
    });
    if (element?.[elementKey]) return `/element/${element[elementKey]}`;
    await wait(250);
  }
  assert.fail(message);
}

async function verifyOpenedRow({ session, record, entry = 'Imported row' }) {
  const selector = `#editor-${record.documentId}[contenteditable="true"]`;
  let state;
  const deadline = Date.now() + 45_000;
  do {
    // The editor can remount as its Yjs document arrives. Inspect the current visible node each time.
    state = await session('POST', '/execute/sync', {
      script: `const [selector, marker, otherMarker] = arguments;
        const visible = el => el.getClientRects().length && getComputedStyle(el).visibility === 'visible' &&
          !el.closest('[hidden], [aria-hidden="true"]');
        const editors = [...document.querySelectorAll(selector)].filter(visible);
        if (editors.length > 1) return 'multiple expected editors';
        if (editors.length === 1) {
          const body = editors[0].innerText;
          if (body.includes(otherMarker)) return 'wrong source body';
          if (body.includes(marker)) return 'ready';
          return 'waiting for source body';
        }
        const parentError = document.querySelector('main [data-wiki-parent-error]')?.getAttribute('data-wiki-parent-error');
        if (parentError && /^(parent|cache|directory|sync)-(unavailable|http-[0-9]{3}|api--?[0-9]{1,5})$/.test(parentError)) {
          return 'parent lookup failed: ' + parentError;
        }
        const alert = [...document.querySelectorAll('[role="alert"]')].find(visible);
        return alert ? 'alert without expected editor' : 'waiting for expected editor';`,
      args: [selector, record.body, record.otherBody],
    });
    if (state === 'ready') return selector;
    assert.notEqual(state, 'wrong source body', `${entry} opened the other duplicate-title row's body`);
    assert.notEqual(state, 'multiple expected editors', `${entry} opened multiple visible row editors`);
    await wait(250);
  } while (Date.now() < deadline);
  assert.fail(`${entry} did not open its source editor (${state})`);
}

async function verifyOpenedRowAndDownload({ session, find, downloads, record }) {
  const selector = await verifyOpenedRow({ session, record });
  const file = `${selector} [data-block-type="file"]`;
  const element = await find(file);
  assert.ok((await session('GET', `${element}/text`)).includes(record.filename),
    'The opened row did not render its own PDF');
  const fileSurface = await find(`${file} .embed-block`);
  await session('POST', '/execute/sync', {
    script: 'arguments[0].scrollIntoView({ block: "center", inline: "nearest" });',
    args: [{ [elementKey]: fileSurface.split('/').pop() }],
  }, 'scrolling the imported PDF into view');
  await hover(session, fileSurface, { fromViewportCorner: true });
  const download = await find(`${file} button[aria-label="Download"]`);
  await session('POST', `${download}/click`, {});
  let downloaded;
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      downloaded = await readFile(join(downloads, record.filename));
      break;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
    await wait(250);
  }
  assert.ok(downloaded, 'The signed-in browser did not download the row PDF from its file toolbar');
  assert.deepEqual(downloaded, record.bytes, 'The file downloaded from the row has unexpected bytes');
  return selector;
}

async function verifyRowBookmarkCycle(browser, databaseViewId, canonicalDatabasePath, coldRow, otherRow) {
  await withSignedInBrowser(browser, async ({ session, documentUrl }) => {
    await expectBrowserUrl(session, documentUrl, 'The signed-in browser did not reach the fixture Index');
    const legacyPath = `/app/${browser.workspaceId}/${databaseViewId}`;
    // The first UUID lookup in this fresh Chrome profile happens before the database or either row is opened.
    for (const [record, path] of [
      [coldRow, legacyPath], [otherRow, canonicalDatabasePath],
      [coldRow, canonicalDatabasePath], [otherRow, legacyPath],
    ]) {
      const url = new URL(path, browser.origin);
      url.searchParams.set('r', record.rowId);
      const expected = new URL(canonicalDatabasePath, browser.origin);
      expected.search = url.search;
      const entry = `${path === legacyPath ? 'UUID' : 'Readable'} bookmark for row ${record.rowId}`;
      await session('POST', '/url', { url: url.href });
      await expectBrowserUrl(session, expected, `${entry} lost its readable page or row query`);
      await verifyOpenedRow({ session, record, entry });
      assert.equal(await session('GET', '/url'), expected.href, `${entry} moved away from its row after opening`);
    }
  });
}

const reviewTabs = '.database-tabs [role="tab"][data-testid^="view-tab-"]';

async function expectReviewsGrid(session, url, { originalId, firstRowId, nameFieldId }, addedIds) {
  await expectBrowserUrl(session, url, 'The Reviews Grid did not retain its readable path and selected view');
  const selected = url.searchParams.get('v') ?? originalId;
  const expected = [originalId, ...addedIds];
  for (const id of expected) {
    const active = id === selected ? 'true' : 'false';
    await findVisibleText(session, `${reviewTabs}[data-testid="view-tab-${id}"][aria-selected="${active}"] .truncate`,
      id === originalId ? 'Reviews' : 'Grid', 'The expected Reviews tab or its selection was missing');
  }
  const ids = await session('POST', '/execute/sync', {
    script: 'return [...document.querySelectorAll(arguments[0])].map(tab => tab.dataset.testid);',
    args: [reviewTabs],
  });
  assert.deepEqual(ids.sort(), expected.map(id => `view-tab-${id}`).sort(),
    'Add View must create exactly one distinct tab and keep the original');
  // Virtual index zero is the header. Check the imported cell in the active Grid by identity.
  const cell = `.grid-table-${selected} [data-row-id="${firstRowId}"] [data-column-id="${nameFieldId}"] .text-cell`;
  await findVisibleText(session, cell, 'Record 0',
    'The selected Reviews Grid did not render its original first record');
}

async function addReviewsGrid({ session, find }, url, grid, existing) {
  await session('POST', '/url', { url: url.href });
  await expectReviewsGrid(session, url, grid, existing);
  await session('POST', `${await find('[data-testid="database-add-view"]')}/click`, {});
  await session('POST', `${await find('[data-testid="database-add-grid"]')}/click`, {});
  await findVisibleText(session, `${reviewTabs}[aria-selected="true"] .truncate`, 'Grid',
    'Add View did not open a new Grid tab');
  const addedId = new URL(await session('GET', '/url')).searchParams.get('v');
  assert.ok(/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(addedId) && addedId !== grid.originalId && !existing.includes(addedId),
    'Add View did not select a distinct Grid UUID');
  const addedUrl = new URL(url);
  addedUrl.searchParams.set('v', addedId);
  await expectReviewsGrid(session, addedUrl, grid, [...existing, addedId]);
  await session('POST', '/refresh', {});
  await expectReviewsGrid(session, addedUrl, grid, [...existing, addedId]);
  return addedId;
}

export async function verifyImportedRowInBrowser({
  canonicalDatabasePath, grid, first, second, nestedDatabase, ...browser
}) {
  const databaseViewId = grid.originalId;
  await verifyRowBookmarkCycle(browser, databaseViewId, canonicalDatabasePath, first, second);
  await verifyRowBookmarkCycle(browser, databaseViewId, canonicalDatabasePath, second, first);
  const downloads = await mkdtemp(join(tmpdir(), 'wiki-row-download-'));
  const addedIds = [];
  try {
    await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
      await expectBrowserUrl(session, documentUrl, 'The imported Index UUID bookmark did not become its readable URL');
      const firstUrl = new URL(canonicalDatabasePath, browser.origin);
      firstUrl.searchParams.set('r', first.rowId);
      // This browser has never opened the table. The row must hydrate without a prior grid visit.
      await session('POST', '/url', { url: firstUrl.href });
      await verifyOpenedRow({ session, record: first });
      await expectBrowserUrl(session, firstUrl, 'The cold bookmark lost its readable page or row ID');
      await session('POST', '/url', { url: documentUrl.href });
      const sections = '.folder-views button[aria-expanded]';
      const sourceSection = await findVisibleText(session, sections, 'Source records',
        'The imported sidebar did not show the configured source section');
      const sourceContentId = await session('GET', `${sourceSection}/attribute/aria-controls`);
      assert.ok(sourceContentId, 'The imported source section does not identify its contents');
      const nestedSection = await findVisibleText(session,
        `[id=${JSON.stringify(sourceContentId)}] button[aria-expanded]`, 'Review databases',
        'The imported sidebar did not show the nested virtual section');
      const nestedContentId = await session('GET', `${nestedSection}/attribute/aria-controls`);
      assert.ok(nestedContentId, 'The nested virtual section does not identify its contents');
      assert.equal(await session('GET', `${nestedSection}/attribute/aria-expanded`), 'false',
        'The optional collapsed section opened on first load');
      await session('POST', `${nestedSection}/click`, {});
      assert.equal(await session('GET', `${nestedSection}/attribute/aria-expanded`), 'true',
        'The collapsed section did not open');
      assert.equal(await session('POST', '/execute/sync', {
        script: `return [...document.querySelectorAll('.folder-views .truncate')].some(element =>
          element.getClientRects().length > 0 && element.innerText.trim() === 'Imported Space'
        );`, args: [],
      }), false, 'The synthetic imported root was visible in the sidebar');
      const reviewsItem = await findVisibleText(session, `[id=${JSON.stringify(nestedContentId)}] .truncate`, 'Reviews',
        'The Reviews page was missing from the nested sidebar section');
      await findVisibleText(session, `[id=${JSON.stringify(nestedContentId)}] span`, '📚',
        'The source icon did not appear on the imported Reviews page in the sidebar');
      await session('POST', `${reviewsItem}/click`, {});
      await expectBrowserUrl(session, new URL(canonicalDatabasePath, browser.origin),
        'Opening Reviews from the projected sidebar did not resolve to its readable URL');
      await session('POST', '/back', {});
      await expectBrowserUrl(session, documentUrl, 'Back from the projected sidebar did not restore the original Index URL');

      await session('POST', '/goog/cdp/execute', {
        cmd: 'Browser.setDownloadBehavior', params: { behavior: 'allow', downloadPath: downloads },
      });
      const firstLink = await find(
        `//*[@id="editor-${browser.viewId}"]//*[@data-slate-string and normalize-space(.)="First record"]`, 'xpath',
      );
      await followBrowserLink(session, firstLink, firstUrl, 'The first source link opened a different row');
      await session('POST', '/refresh', {});
      await verifyOpenedRowAndDownload({ session, find, downloads, record: first });
      await session('POST', '/url', { url: documentUrl.href });
      const link = await find(
        `//*[@id="editor-${browser.viewId}"]//*[@data-slate-string and normalize-space(.)="Second record"]`, 'xpath',
      );
      const target = new URL(canonicalDatabasePath, browser.origin);
      target.searchParams.set('r', second.rowId);
      await followBrowserLink(session, link, target,
        'Clicking the Index link did not open the readable Reviews URL for the Second record');

      // Each saved row URL starts a new document load, including a fresh readable-path lookup.
      await session('POST', '/refresh', {});
      const selector = await verifyOpenedRowAndDownload({ session, find, downloads, record: second });

      if (nestedDatabase) {
        const nestedLink = await findVisibleText(session, `${selector} [data-slate-string]`, nestedDatabase.linkTitle,
          'The outer row editor did not show its nested database link');
        await followBrowserLink(session, nestedLink, new URL(nestedDatabase.path, browser.origin),
          'Clicking the outer row link did not open its nested database at the readable URL');
        await findVisibleText(session, '[data-row-id][data-index] .text-cell', nestedDatabase.rowTitle,
          'The opened nested Grid did not show the imported child row');
      }
      // Exercise consecutive creations with the same default label. Only IDs distinguish them.
      const page = new URL(canonicalDatabasePath, browser.origin);
      for (let i = 0; i < 2; i++) {
        addedIds.push(await addReviewsGrid({ session, find }, page, grid, addedIds));
      }
    });
  } finally {
    await rm(downloads, { recursive: true, force: true });
  }

  // A reload alone can reuse local Yjs state. Sign in with a fresh Chrome profile
  // and switch both ways through the actual tab labels, starting at the original URL.
  const reviews = { ...browser, viewId: databaseViewId, canonicalPath: canonicalDatabasePath };
  await withSignedInBrowser(reviews, async ({ session, find, documentUrl }) => {
    await expectReviewsGrid(session, documentUrl, grid, addedIds);
    for (const id of [...addedIds, databaseViewId]) {
      const label = await find(`${reviewTabs}[data-testid="view-tab-${id}"] span.truncate`);
      await session('POST', `${label}/click`, {});
      const url = new URL(documentUrl);
      url.searchParams.set('v', id);
      await expectReviewsGrid(session, url, grid, addedIds);
    }
    console.log('The owner added two Grids, reloaded each and reopened all three tabs after a fresh sign-in');
  });
  return addedIds;
}

export async function verifyDatabaseRowsInBrowser({ waitForNewRow, verifyRow, documentIdForRow, ...browser }) {
  await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
    async function click(selector) {
      await session('POST', `${await find(selector)}/click`, {});
    }

    const newRowButton = '[data-testid="database-new-row"]';
    await expectBrowserUrl(session, documentUrl, 'The database UUID bookmark did not become a readable URL');
    await click(newRowButton);
    await expectBrowserUrl(session, documentUrl, 'Adding a database row changed the readable view URL');
    const rowId = await waitForNewRow();
    const row = `[data-row-id="${rowId}"]`;
    await hover(session, await find(row));
    await click(`${row} [data-testid="database-open-row"]`);

    const title = await find('[role="dialog"] textarea[placeholder="Untitled"]:not([readonly])');
    const rowTitle = 'Wiki browser row title';
    await session('POST', `${title}/value`, { text: rowTitle });
    assert.equal(await session('GET', `${title}/property/value`), rowTitle,
      'The browser row title field did not accept keyboard input');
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
    await hover(session, await find(row));
    await click(`${row} [data-testid="database-row-menu"]`);
    await click('[data-testid="database-duplicate-row"]');
    const duplicateId = await waitForNewRow(rowId);
    assert.notEqual(duplicateId, rowId);
    await verifyRow(duplicateId, rowTitle);
  });
}
