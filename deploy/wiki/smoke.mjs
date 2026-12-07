import assert from 'node:assert/strict';
import { createHash, randomUUID } from 'node:crypto';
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

async function newUser(email = `wiki-${randomUUID()}@example.com`) {
  const credentials = {
    email,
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

async function inviteMember(owner, member, email, workspaceId) {
  await appData(`/api/workspace/${workspaceId}/invite`, json('POST', [
    { email, role: 'Member', skip_email_send: true },
  ], owner));
  const invitations = await appData('/api/workspace/invite', json('GET', undefined, member));
  const invitation = invitations.find((entry) => entry.workspace_id === workspaceId);
  assert.ok(invitation, 'The named test invitation was not issued');
  await appData(`/api/workspace/accept-invite/${invitation.invite_id}`, json('POST', undefined, member));
}

function rowDocumentId(rowId) {
  const uuid = createHash('sha1')
    .update(Buffer.from(rowId.replaceAll('-', ''), 'hex')).update('document_id').digest();
  uuid[6] = (uuid[6] & 0x0f) | 0x50;
  uuid[8] = (uuid[8] & 0x3f) | 0x80;
  return uuid.subarray(0, 16).toString('hex').replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
}

const shell = await fetch(origin, { signal: AbortSignal.timeout(10_000) });
assert.ok(shell.ok, 'The web entry point is unavailable');
assert.equal(new URL(shell.url).origin, origin.origin, 'The web entry point must stay on the wiki origin');
assert.match(shell.headers.get('content-type') ?? '', /text\/html/);

const owner = await newUser();
const otherEmail = `wiki-${randomUUID()}@example.com`;
const other = await newUser(otherEmail);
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

const databasePath = `/api/workspace/${projectId}/database`;
const projectDatabases = await appData(databasePath, json('GET', undefined, owner));
const projects = projectDatabases.find((database) => database.views.some((view) => view.name === 'Projects'));
assert.ok(projects, 'The imported projects database was not found');
const projectStorage = `/api/file_storage/${projectId}`;
const projectFiles = await appData(`${projectStorage}/blobs`, json('GET', undefined, owner));
const cellFile = 'c9Ju1jv95fPw6irxJACDKPDox_-hfd-3_blIEapMaZc=.png';
assert.ok(projectFiles.some((file) => file.file_id === `${projects.id}_${cellFile}`),
  'The imported database media cell attachment was not found');
const cellAsset = `${projectStorage}/v1/blob/${projects.id}/${encodeURIComponent(cellFile)}`;
const rowPath = `${databasePath}/${projects.id}/row`;
const projectRows = await appData(rowPath, json('GET', undefined, owner));
assert.ok(projectRows.length > 0, 'The imported projects database had no rows');
const rowIds = new URLSearchParams({ ids: projectRows.map((row) => row.id).join(',') });
const rowDetails = await appData(`${rowPath}/detail?${rowIds}`, json('GET', undefined, owner));
const projectRow = rowDetails.find((row) => row.has_doc);
assert.ok(projectRow, 'The imported database had no row page');
const rowFolder = `${projectStorage}/v1/blob/${rowDocumentId(projectRow.id)}`;
const rowText = 'Attachment inside a database row page';
const rowFile = await appData(rowFolder, {
  method: 'PUT',
  headers: { authorization: `Bearer ${owner}`, 'content-type': 'text/plain' },
  body: rowText,
});
const rowAsset = `${rowFolder}/${encodeURIComponent(rowFile.file_id)}`;
assert.equal(await (await ok(rowAsset, json('GET', undefined, owner))).text(), rowText);
for (const path of [cellAsset, rowAsset]) {
  assert.equal((await request(path, json('GET', undefined, other))).status, 403);
}
await inviteMember(owner, other, otherEmail, projectId);
for (const path of [cellAsset, rowAsset]) {
  assert.ok((await (await ok(path, json('GET', undefined, other))).arrayBuffer()).byteLength > 0);
}
await appData(`/api/workspace/${projectId}/leave`, json('POST', undefined, other));
assert.equal((await request(rowAsset, json('GET', undefined, other))).status, 403);

const blogId = await importWorkspace(owner, 'blog_post.zip', 'Wiki attachment fixture');
const blogFolder = await folder(owner, blogId);
const blogPage = blogFolder.children.find((space) => space.name === 'Imported Space')?.children[0];
assert.ok(blogPage, 'The imported attachment fixture has no page');
const file = 'PGTRCFsf2duc7iP3KjE62Xs8LE7B96a0aQtLtGtfIcw=.jpg';
const asset = `/api/file_storage/${blogId}/v1/blob/${blogPage.view_id}/${encodeURIComponent(file)}`;
const metadata = `/api/file_storage/${blogId}/v1/metadata/${blogPage.view_id}/${encodeURIComponent(file)}`;
for (const path of [asset, metadata, `/api/file_storage/${blogId}/blobs`]) {
  assert.equal((await request(path)).status, 401, 'A signed-out reader could access attachment data');
  assert.equal((await request(path, json('GET', undefined, other))).status, 403,
    'An unrelated user could access attachment data');
}

const image = await ok(asset, json('GET', undefined, owner));
assert.ok((await image.arrayBuffer()).byteLength > 0, 'The imported image is empty');
assert.equal(image.headers.get('content-type'), 'image/jpeg');
assert.equal(image.headers.get('cache-control'), 'private, no-store');
await appData(metadata, json('GET', undefined, owner));

const attachmentFolder = `/api/file_storage/${blogId}/v1/blob/${blogPage.view_id}`;
const htmlFixture = '<p>Wiki attachment fixture</p>';
const htmlFile = await appData(attachmentFolder, {
  method: 'PUT',
  headers: { authorization: `Bearer ${owner}`, 'content-type': 'text/html' },
  body: htmlFixture,
});
const download = await ok(
  `${attachmentFolder}/${encodeURIComponent(htmlFile.file_id)}`,
  json('GET', undefined, owner),
);
assert.equal(download.headers.get('content-type'), 'application/octet-stream');
assert.equal(download.headers.get('content-disposition'), 'attachment');
assert.equal(download.headers.get('x-content-type-options'), 'nosniff');
assert.equal(await download.text(), htmlFixture);

await inviteMember(owner, other, otherEmail, blogId);
await ok(asset, json('GET', undefined, other));

const privateSpace = await appData(`/api/workspace/${blogId}/space`, json('POST', {
  name: 'Private attachment fixture',
  space_permission: 1,
  space_icon: 'space_icon_1',
  space_icon_color: '0xFFA34AFD',
}, owner));
const privateFolder = `/api/file_storage/${blogId}/v1/blob/${privateSpace.view_id}`;
const { file_id: privateFile } = await appData(privateFolder, {
  method: 'PUT',
  headers: { authorization: `Bearer ${owner}`, 'content-type': 'text/plain' },
  body: 'Private attachment fixture',
});
const privateAsset = `${privateFolder}/${encodeURIComponent(privateFile)}`;
await ok(privateAsset, json('GET', undefined, owner));
assert.equal((await request(privateAsset, json('GET', undefined, other))).status, 403);
assert.equal((await request(privateAsset, json('DELETE', undefined, other))).status, 403);
await appData(`/api/workspace/${blogId}/leave`, json('POST', undefined, other));
assert.equal((await request(asset, json('GET', undefined, other))).status, 403);

const attachmentSession = '/api/file_storage/session';
assert.equal((await request(attachmentSession, { method: 'POST' })).status, 401);
const issued = await ok(attachmentSession, json('POST', undefined, owner));
assert.equal(issued.status, 204);
const setting = issued.headers.get('set-cookie');
assert.ok(setting, 'The browser attachment session was not issued');
assert.match(setting, /; HttpOnly/i);
assert.match(setting, /; SameSite=Strict/i);
assert.match(setting, /; Path=\/api\/file_storage/i);
const headers = { cookie: setting.split(';', 1)[0] };
assert.equal((await ok(asset, { headers })).headers.get('content-type'), 'image/jpeg');
assert.equal((await request(asset, { headers: { ...headers, 'sec-fetch-site': 'same-site' } })).status, 403);
assert.equal((await ok(attachmentSession, { method: 'DELETE', headers })).status, 204);
assert.equal((await request(asset, { headers })).status, 401, 'The attachment session survived logout');
console.log('Wiki sign-in, Notion import, page and database attachments, browser sessions and revocation verified');
