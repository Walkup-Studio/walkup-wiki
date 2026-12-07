import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { setTimeout as wait } from 'node:timers/promises';

const origin = new URL(process.env.WIKI_TEST_ORIGIN ?? 'http://localhost:18080');
assert.equal(origin.protocol, 'http:', 'Use a disposable HTTP stack');
assert.ok(['localhost', '127.0.0.1'].includes(origin.hostname), 'Use a loopback stack');

function request(path, options = {}) {
  return fetch(new URL(path, origin), {
    redirect: 'error',
    signal: AbortSignal.timeout(10_000),
    ...options,
  });
}

function json(method, body, token) {
  return {
    method,
    headers: {
      ...(token && { authorization: `Bearer ${token}` }),
      ...(body && { 'content-type': 'application/json' }),
      'x-host': origin.origin,
    },
    ...(body && { body: JSON.stringify(body) }),
  };
}

async function ok(path, options) {
  const response = await request(path, options);
  // The verification and storage endpoints can contain credentials in the URL.
  assert.ok(response.ok, `Unexpected HTTP status ${response.status} from the pilot`);
  return response;
}

async function appData(path, options) {
  const response = await ok(path, options);
  const payload = await response.json();
  assert.equal(payload.code, 0, 'The pilot returned an AppFlowy error');
  return payload.data;
}

async function newUser() {
  const credentials = {
    email: `wiki-${randomUUID()}@example.com`,
    password: `Pilot-${randomUUID()}`,
  };
  await ok('/gotrue/signup', json('POST', credentials));
  const response = await ok('/gotrue/token?grant_type=password', json('POST', credentials));
  const { access_token: token } = await response.json();
  assert.ok(token, 'GoTrue did not issue an access token');
  await appData(`/api/user/verify/${encodeURIComponent(token)}`);
  return token;
}

async function importWorkspace(token, fixture, name) {
  const archive = await readFile(new URL(`../../tests/workspace/asset/${fixture}`, import.meta.url));
  const { task_id: taskId, presigned_url: presignedUrl } = await appData(
    '/api/import/create',
    json('POST', { workspace_name: name, content_length: archive.length }, token),
  );
  const upload = new URL(presignedUrl);
  assert.equal(upload.origin, origin.origin, 'The presigned endpoint must use the wiki origin');
  assert.ok(upload.pathname.startsWith('/minio-api/'), 'The import must use the wiki storage proxy');
  const uploaded = await request(upload, {
    method: 'PUT',
    headers: { 'content-type': 'application/zip', 'content-length': String(archive.length) },
    body: archive,
    signal: AbortSignal.timeout(30_000),
  });
  if (!uploaded.ok) {
    const storageCode = (await uploaded.text()).match(/<Code>([A-Za-z0-9]+)<\/Code>/)?.[1];
    assert.fail(`Signed Notion upload returned HTTP ${uploaded.status}${storageCode ? ` (${storageCode})` : ''}`);
  }

  for (let attempt = 0; attempt < 50; attempt += 1) {
    const { tasks } = await appData('/api/import', json('GET', undefined, token));
    const task = tasks.find((entry) => entry.task_id === taskId);
    if (task?.status === 1) {
      const workspaces = await appData('/api/workspace', json('GET', undefined, token));
      const workspace = workspaces.find((entry) => entry.workspace_name === name);
      assert.ok(workspace, 'Completed import is missing from the workspace list');
      return workspace.workspace_id;
    }
    await wait(3_000);
  }
  assert.fail('Notion import did not complete within 150 seconds');
}

async function folder(token, workspaceId) {
  return appData(`/api/workspace/${workspaceId}/folder?depth=4`, json('GET', undefined, token));
}

const shell = await fetch(origin, { signal: AbortSignal.timeout(10_000) });
assert.ok(shell.ok, 'The web entry point is unavailable');
assert.equal(new URL(shell.url).origin, origin.origin, 'The web entry point must stay on the wiki origin');
assert.match(shell.headers.get('content-type') ?? '', /text\/html/);

const owner = await newUser();
const other = await newUser();
const projectId = await importWorkspace(owner, 'project&task.zip', 'Wiki project fixture');
const projectFolder = await folder(owner, projectId);
const projectPage = projectFolder.children.find((space) => space.name === 'Imported Space')
  ?.children.find((page) => page.name === 'Projects & Tasks');
assert.ok(projectPage, 'Notion page hierarchy was not preserved');
assert.deepEqual(projectPage.children.map((page) => page.name).sort(), ['Projects', 'Tasks']);

const otherWorkspaces = await appData('/api/workspace', json('GET', undefined, other));
assert.ok(!otherWorkspaces.some((entry) => entry.workspace_id === projectId));
const denial = await request(`/api/workspace/${projectId}/folder?depth=4`, json('GET', undefined, other));
const denialBody = denial.ok ? await denial.json() : undefined;
const denied = denial.status === 401 || denial.status === 403
  || [1011, 1012].includes(denialBody?.code);
assert.ok(denied, 'Uninvited account could read the imported workspace');

const blogId = await importWorkspace(owner, 'blog_post.zip', 'Wiki attachment fixture');
const blogFolder = await folder(owner, blogId);
const blogPage = blogFolder.children.find((space) => space.name === 'Imported Space')?.children[0];
assert.ok(blogPage, 'The imported attachment fixture has no page');
const file = 'PGTRCFsf2duc7iP3KjE62Xs8LE7B96a0aQtLtGtfIcw=.jpg';
const image = await ok(
  `/api/file_storage/${blogId}/v1/blob/${blogPage.view_id}/${encodeURIComponent(file)}`,
  json('GET', undefined, owner),
);
assert.ok((await image.arrayBuffer()).byteLength > 0, 'The imported image is empty');
console.log('Wiki web entry, two users, private workspace, Notion hierarchy and attachment verified');
