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

export async function verifyEditorInBrowser({ origin, workspaceId, viewId, credentials, savedText, verifySaved }) {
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
      assert.ok(element?.[elementKey], `The editor browser fixture is missing ${selector}`);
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
  } finally {
    try {
      await closeSession?.();
    } finally {
      driver.kill();
    }
  }
}
