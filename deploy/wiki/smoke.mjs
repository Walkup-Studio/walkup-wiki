import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createHash, randomBytes, randomInt, randomUUID } from 'node:crypto';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { request as httpRequest } from 'node:http';
import { setTimeout as wait } from 'node:timers/promises';
import { verifyDatabaseRowsInBrowser, verifyEditorInBrowser, verifyImportedRowInBrowser, verifyRestoredViewInBrowser, verifyWikiInBrowser } from './smoke-browser.mjs';
import { verifyStudioTemplatesInBrowser } from './smoke-studio-templates.mjs';

const origin = new URL(process.env.WIKI_TEST_ORIGIN ?? 'http://localhost:18080');
assert.equal(origin.protocol, 'http:', 'Use a disposable HTTP stack');
assert.ok(['localhost', '127.0.0.1'].includes(origin.hostname), 'Use a loopback stack');

const browserFailures = [];
const wikiPathEndpoint = '/api/wiki/path';

async function recordBrowserCheck(result, successMessage) {
  try {
    await result;
    console.log(successMessage);
  } catch (error) {
    console.error(error.message);
    browserFailures.push(error);
  }
}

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
  assert.equal(payload.code, 0, 'The pilot returned a Wiki API error');
  return payload.data;
}

async function expectDenied(path, options, message, { concealed = false } = {}) {
  const response = await request(path, options);
  const code = response.ok ? (await response.json()).code : undefined;
  assert.ok(
    [401, 403].includes(response.status) || [1011, 1012].includes(code)
      || (concealed && (response.status === 404 || code === -2)),
    message,
  );
}

function resolveWikiPath(token, workspace, page) {
  return appData(wikiPathEndpoint, json('POST', { workspace, page }, token));
}

function databaseByView(databasePath, viewId) {
  return `${databasePath}?${new URLSearchParams({ view_id: viewId })}`;
}

function readablePagePath({ workspace_slug: workspace, page_slug: page }) {
  assert.match(workspace, /^[a-z0-9]+(?:-[a-z0-9]+)*$/);
  assert.match(page, /^[a-z0-9]+(?:-[a-z0-9]+)*$/);
  return `/app/${workspace}/${page}`;
}

function userCredentials() {
  return {
    email: `wiki-${randomUUID()}@example.com`,
    password: `Pilot-${randomUUID()}`,
  };
}

async function newUser(credentials = userCredentials()) {
  await ok('/gotrue/signup', json('POST', credentials));
  const response = await ok('/gotrue/token?grant_type=password', json('POST', credentials));
  const { access_token: token, refresh_token: refreshToken, user } = await response.json();
  assert.ok(token && refreshToken && user?.id, 'GoTrue did not issue a user session');
  await appData(`/api/user/verify/${encodeURIComponent(token)}`);
  const profile = await appData('/api/user/profile', json('GET', undefined, token));
  assert.equal(profile.uuid, user.id, 'Cloud returned a different user for the password grant');
  const rotated = await ok('/gotrue/token?grant_type=refresh_token', json('POST', { refresh_token: refreshToken }));
  const { access_token: refreshedToken } = await rotated.json();
  assert.ok(refreshedToken, 'GoTrue did not issue a refreshed access token');
  const refreshedProfile = await appData('/api/user/profile', json('GET', undefined, refreshedToken));
  assert.equal(refreshedProfile.uuid, user.id, 'Cloud returned a different user after refresh');
  return refreshedToken;
}

async function verifyStarterToDos(token) {
  const get = (path) => appData(path, json('GET', undefined, token));
  const workspaces = await get('/api/workspace');
  assert.equal(workspaces.length, 1, 'A fresh user must have one starter workspace');
  const path = `/api/workspace/${workspaces[0].workspace_id}`;
  const databases = await get(`${path}/database`);
  const todos = databases.find((database) => database.views.some((view) => view.name === 'To-dos'));
  assert.ok(todos, 'The starter To-dos database is missing');
  assert.equal(todos.views.length, 2, 'The starter database must register Board and Grid');
  const board = todos.views.find((view) => view.name === 'To-dos' && view.layout === 2);
  const grid = todos.views.find((view) => view.name === 'Grid' && view.layout === 1);
  assert.ok(board && grid, 'The starter To-dos Board and Grid must have their original layouts');
  assert.notEqual(board.view_id, grid.view_id);

  const rows = await get(`${path}/database/${todos.id}/row`);
  const expectedIds = rows.map((row) => row.id).sort();
  assert.equal(expectedIds.length, 5, 'The starter database must have five rows');
  for (const view of [board, grid]) {
    const selected = await get(databaseByView(`${path}/database`, view.view_id));
    assert.deepEqual(selected, [{ id: todos.id, views: [view] }],
      `The ${view.name} lookup must return its physical To-dos database and only the requested alias`);
    const page = await get(`${path}/page-view/${view.view_id}`);
    assert.equal(page.view.view_id, view.view_id);
    assert.deepEqual(Object.keys(page.data.row_data).sort(), expectedIds,
      `The starter ${view.name} view must return all five database rows`);
  }
  const address = await resolveWikiPath(token, workspaces[0].workspace_id, board.view_id);
  assert.match(readablePagePath(address), /^\/app\/my-workspace(?:-[0-9]+)?\/to-dos$/);
  const reopened = await resolveWikiPath(token, address.workspace_slug, address.page_slug);
  assert.equal(reopened.workspace_id, workspaces[0].workspace_id);
  assert.equal(reopened.page_id, board.view_id);
  console.log('Starter To-dos Board and Grid opened with the same five rows');
  return address;
}

async function importWorkspace(token, fixture, name) {
  const fixtures = new URL('../../tests/workspace/asset/', import.meta.url);
  const archive = Buffer.isBuffer(fixture) ? fixture : await readFile(new URL(fixture, fixtures));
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
    assert.ok(!task || task.status === 0, `Notion import finished with status ${task?.status}`);
    await wait(3_000);
  }
  assert.fail('Notion import did not complete within 150 seconds');
}

async function verifyImportedRowAttachment({ owner, other, workspaceId, documentId, content, bytes, extension = 'pdf' }) {
  const hash = createHash('sha256').update(bytes).digest('base64').replaceAll('/', '_').replaceAll('+', '-');
  const assetPath = `/api/file_storage/${workspaceId}/v1/blob/${documentId}/${hash}.${extension}`;
  assert.ok(decodeURIComponent(content).includes(assetPath), 'Missing file link on the imported row document');
  const ownerFile = await ok(assetPath, json('GET', undefined, owner));
  assert.deepEqual(Buffer.from(await ownerFile.arrayBuffer()), bytes);
  assert.equal((await request(assetPath)).status, 401);
  assert.equal((await request(assetPath, json('GET', undefined, other))).status, 403);
}

async function verifyRowImageImport(owner, other, missing) {
  const fixture = missing ? 'notion-row-missing-attachment.zip' : 'notion-row-complete.zip';
  const workspaceId = await importWorkspace(owner, fixture, fixture.slice(0, -4));
  const path = `/api/workspace/${workspaceId}`;
  const get = (url) => appData(url, json('GET', undefined, owner));
  const tables = await get(`${path}/database`);
  const reviews = tables.find((table) => table.views.some((view) => view.name === 'Reviews'));
  assert.ok(reviews, 'Missing Reviews database');
  const grid = reviews.views.find((view) => view.name === 'Reviews');
  const rowPath = `${path}/database/${reviews.id}/row`;
  const rows = await get(rowPath);
  assert.equal(rows.length, 1);
  const [row] = await get(`${rowPath}/detail?ids=${rows[0].id}`);
  assert.ok(row.has_doc);
  assert.equal(row.cells.Name, 'Launch review');
  assert.equal(row.cells.Code, 'R-17');
  assert.equal(String(row.cells.Estimate), '8');
  const documentId = rowDocumentId(row.id);
  const rowView = await get(`${path}/folder?root_view_id=${documentId}&depth=1`);
  assert.equal(rowView.parent_view_id, grid.view_id);
  assert.equal(rowView.view_id, documentId);
  assert.equal(rowView.children.length, 1);
  const [child] = rowView.children;
  assert.equal(child.name, 'Handoff notes');
  assert.equal(child.parent_view_id, documentId);

  const collabPath = (id) => `/api/workspace/v1/${workspaceId}/collab/${id}`;
  const doc = (await get(`${collabPath(documentId)}/json?collab_type=0`)).collab.document;
  const childDoc = (await get(`${collabPath(child.view_id)}/json?collab_type=0`)).collab.document;
  assert.ok(JSON.stringify(doc).includes('Confirm the release checklist.'));
  assert.ok(JSON.stringify(childDoc).includes('Verify the blue swatch before approval.'));
  const { doc_state: state } = await get(`${collabPath(documentId)}?collab_type=0`);
  assert.ok(Buffer.from(state).includes(Buffer.from(new URL(`/app/${workspaceId}/${child.view_id}`, origin).href)),
    'The row link should target its nested page');

  const images = Object.values(doc.blocks).filter((block) => block.ty === 'image');
  if (missing) {
    assert.equal(images.length, 0);
    assert.ok(JSON.stringify(doc).includes('Evidence swatch (not included in export)'));
    assert.deepEqual(await get(`/api/file_storage/${workspaceId}/blobs`), []);
    console.log('Missing-PNG fixture completed with its nested page, placeholder and zero uploaded files');
  } else {
    assert.equal(images.length, 1);
    const data = JSON.parse(images[0].data);
    assert.equal(data.alt, 'Evidence swatch');
    const archive = fileURLToPath(new URL(`../../tests/workspace/asset/${fixture}`, import.meta.url));
    const bytes = execFileSync('unzip', ['-p', archive, 'Reviews/Launch review/evidence.png']);
    await verifyImportedRowAttachment({ owner, other, workspaceId, documentId, content: data.url, bytes, extension: 'png' });
    console.log('Complete PNG fixture retained the row, nested page, link, image alt text, PNG bytes and file access controls');
  }
}

async function verifyRestoredNotionProperties(owner, other, credentials) {
  // This existing synthetic account intentionally matches the archived person's display name.
  await appData('/api/user/update', json('POST', { name: 'Quill Pilot' }, other));
  const outsider = await appData('/api/user/profile', json('GET', undefined, other));
  assert.equal(outsider.name, 'Quill Pilot');

  const generator = fileURLToPath(new URL('../../script/notion_restore/pilot_fixture.py', import.meta.url));
  const dir = await mkdtemp(join(tmpdir(), 'wiki-properties-'));
  let workspaceId;
  try {
    const archive = join(dir, 'prepared.zip');
    execFileSync('python3', [generator, archive]);
    workspaceId = await importWorkspace(owner, await readFile(archive), 'Wiki restored properties fixture');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
  const get = (path) => appData(path, json('GET', undefined, owner));
  const api = `/api/workspace/${workspaceId}`;
  const collab = async (id, type) =>
    (await get(`/api/workspace/v1/${workspaceId}/collab/${id}/json?collab_type=${type}`)).collab;
  const tables = await get(`${api}/database`);
  const table = tables.find((item) => item.views.some((view) => view.name === 'Beacon Trials'));
  assert.ok(table, 'The prepared database was not imported');
  const restored = table.views.find((view) => view.name === 'Open Beacons');
  assert.ok(restored, 'The restored linked grid is missing');

  const { database } = await collab(table.id, 1);
  const fields = Object.values(database.fields);
  const observer = fields.find((f) => f.name === 'Observer');
  const date = fields.find((f) => f.name === 'Visit date');
  assert.equal(Number(observer.ty), 0, 'Archived people should retain display attribution in a text field');
  assert.equal(Number(date.ty), 2, 'The visit date should be a native Wiki date');
  const rowPath = `${api}/database/${table.id}/row`;
  const rows = await get(rowPath);
  const ids = new URLSearchParams({ ids: rows.map((row) => row.id).join(',') });
  const details = await get(`${rowPath}/detail?${ids}`);
  const rowIds = Object.fromEntries(details.map((row) => [row.cells.Name, row.id]));
  assert.deepEqual(Object.keys(rowIds).sort(), ['Copper Beacon', 'Ivory Beacon', 'Silver Beacon']);
  assert.equal(rows.length, 3);
  const copper = (await collab(rowIds['Copper Beacon'], 4)).data.cells;
  assert.equal(copper[observer.id].data, 'Quill Pilot');
  assert.deepEqual(JSON.parse(copper[observer.id].notion_people).users, [
    { label: 'Quill Pilot', notion_user_id: 'b0000000000000000000000000000031' },
  ]);
  assert.equal(copper[date.id].data, '1932955200');
  assert.equal(copper[date.id].notion_start_day, '2031-04-03');
  assert.equal(copper[date.id].include_time, false);
  assert.equal(String(copper[date.id].notion_source_start), copper[date.id].data);

  const members = await get(`${api}/member`);
  assert.deepEqual(members.map((member) => member.role), ['Owner']);
  assert.equal(members[0].email, credentials.email);
  const invitations = await appData('/api/workspace/invite', json('GET', undefined, other));
  assert.ok(!invitations.some((invitation) => invitation.workspace_id === workspaceId));
  await expectDenied(`${api}/page-view/${restored.view_id}`, json('GET', undefined, other),
    'The archived display name granted access to a matching account', { concealed: true });
  console.log('Native date, source person attribution, and matching-account access checks passed');

  if (process.env.WIKI_BROWSER_SMOKE === '1') {
    const address = await resolveWikiPath(owner, workspaceId, restored.view_id);
    await recordBrowserCheck(verifyRestoredViewInBrowser({
      origin, workspaceId, credentials, viewId: restored.view_id,
      canonicalPath: readablePagePath(address),
      expectedRowIds: [rowIds['Ivory Beacon'], rowIds['Copper Beacon']],
    }), 'The restored Open Beacons grid displays exactly Ivory then Copper; Silver is filtered out');
  }
}

async function verifyModernNotionImport(owner, other, credentials) {
  const generator = fileURLToPath(new URL('../../tests/workspace/asset/modern_notion.py', import.meta.url));
  const archive = execFileSync('python3', [generator]);
  const id = await importWorkspace(owner, archive, 'Wiki linked records fixture');
  const api = `/api/workspace/${id}/database`;
  const get = (path) => appData(path, json('GET', undefined, owner));
  const tables = await get(api);
  const db = tables.find((database) => database.views.some((view) => view.name === 'Reviews'));
  assert.ok(db, 'Missing modern CSV database');
  const view = db.views.find((item) => item.name === 'Reviews');
  const rowPath = `${api}/${db.id}/row`;
  const rows = await get(rowPath);
  assert.equal(rows.length, 141, 'The browser fixture must include both bookmarked rows and their siblings');
  const details = await get(`${rowPath}/detail?${new URLSearchParams({ ids: rows.map((row) => row.id).join(',') })}`);
  const reviewsPage = await get(`/api/workspace/${id}/page-view/${view.view_id}`);
  const collabPath = (objectId) => `/api/workspace/v1/${id}/collab/${objectId}`;
  const doc = async (objectId) => JSON.stringify((await get(`${collabPath(objectId)}/json?collab_type=0`)).collab);
  // The JSON representation flattens formatted text and omits link attributes.
  const hasStoredLink = async (objectId, path) => {
    const { doc_state: state } = await get(`${collabPath(objectId)}?collab_type=0`);
    return Buffer.from(state).includes(Buffer.from(new URL(path, origin).href));
  };
  for (const code of ['First', 'Second']) {
    const row = details.find((item) => item.cells.Code === code);
    assert.ok(row?.has_doc, `Missing page for ${code} record`);
    assert.ok(reviewsPage.data.row_data[row.id]?.length, `The Reviews page did not deliver the ${code} row`);
    const documentId = rowDocumentId(row.id);
    const rowPage = await get(`/api/workspace/${id}/page-view/${documentId}`);
    assert.equal(rowPage.view.view_id, documentId);
    if (code === 'Second') {
      assert.equal(rowPage.view.parent_view_id, view.view_id, 'The row that owns Follow-ups lost its Reviews parent');
    }
    assert.ok(rowPage.data.encoded_collab.length > 0, `The ${code} row page has no readable document`);
    const content = await doc(documentId);
    assert.ok(content.includes(`Body of the ${code.toLowerCase()} record.`), 'The imported row opened the wrong page');
    const bytes = Buffer.from(`%PDF-1.4\n${code} private attachment\n%%EOF\n`);
    await verifyImportedRowAttachment({ owner, other, workspaceId: id, documentId, content, bytes });
  }
  const importedFolder = await folder(owner, id);
  const importedSpace = importedFolder.children.find((space) => space.name === 'Imported Space' && space.is_space);
  assert.ok(importedSpace, 'Missing the fixture’s imported root space');
  const pending = [importedSpace];
  let index;
  while (pending.length && !index) {
    const item = pending.pop();
    if (item.name === 'Index') index = item;
    else pending.push(...(item.children ?? []));
  }
  assert.ok(index, 'Missing index page');
  const first = details.find((row) => row.cells.Code === 'First');
  const second = details.find((row) => row.cells.Code === 'Second');
  const indexPage = await get(`/api/workspace/${id}/page-view/${index.view_id}`);
  const storedIndex = Buffer.from(indexPage.data.encoded_collab);
  for (const record of [first, second]) {
    const link = new URL(`/app/${id}/${view.view_id}?r=${record.id}`, origin).href;
    assert.ok(storedIndex.includes(link), `The index is missing the ${record.cells.Code} row link`);
  }

  const followUps = tables.find((database) => database.views.some((item) => item.name === 'Follow-ups'));
  assert.ok(followUps, 'The nested Follow-ups database is missing from the workspace catalog');
  const childGrid = followUps.views.find((item) => item.name === 'Follow-ups' && item.layout === 1);
  assert.ok(childGrid, 'The nested Follow-ups database has no registered Grid');
  assert.ok(await hasStoredLink(rowDocumentId(second.id), `/app/${id}/${childGrid.view_id}`),
    'The second record did not link to its nested Grid');
  const childRowPath = `${api}/${followUps.id}/row`;
  const childRows = await get(childRowPath);
  assert.equal(childRows.length, 1);
  const [childRow] = childRows;
  const [checklist] = await get(`${childRowPath}/detail?${new URLSearchParams({ ids: childRow.id })}`);
  assert.equal(checklist?.cells.Name, 'Checklist');
  assert.equal(checklist?.cells.Code, 'Child');
  assert.ok(checklist?.has_doc, 'The nested Checklist row has no native page');
  const childPage = await get(`/api/workspace/${id}/page-view/${childGrid.view_id}`);
  assert.equal(childPage.view.view_id, childGrid.view_id);
  assert.equal(childPage.view.parent_view_id, rowDocumentId(second.id), 'The nested Grid was moved out of its row page');
  assert.equal(childPage.view.layout, 1);
  assert.ok(childPage.data.encoded_collab.length > 0, 'The nested Grid has no readable collab');
  assert.deepEqual(Object.keys(childPage.data.row_data), [childRow.id]);
  const childDocumentId = rowDocumentId(childRow.id);
  const childContent = await doc(childDocumentId);
  assert.ok(childContent.includes('Body of the follow-up record.'), 'The Checklist row did not retain its source Markdown');
  await verifyImportedRowAttachment({
    owner, other, workspaceId: id, documentId: childDocumentId, content: childContent,
    bytes: Buffer.from('%PDF-1.4\nChild private attachment\n%%EOF\n'),
  });

  const [indexAddress, reviewsAddress, childAddress] = await Promise.all([
    resolveWikiPath(owner, id, index.view_id),
    resolveWikiPath(owner, id, view.view_id),
    resolveWikiPath(owner, id, childGrid.view_id),
  ]);
  const canonicalPath = readablePagePath(indexAddress);
  const canonicalDatabasePath = readablePagePath(reviewsAddress);
  const canonicalChildPath = readablePagePath(childAddress);
  assert.match(canonicalPath, /^\/app\/wiki-linked-records-fixture(?:-[0-9]+)?\/index$/);
  assert.equal(canonicalDatabasePath, `/app/${indexAddress.workspace_slug}/reviews`);
  assert.equal(canonicalChildPath, `/app/${indexAddress.workspace_slug}/follow-ups`);
  for (const [address, pageId] of [
    [indexAddress, index.view_id], [reviewsAddress, view.view_id], [childAddress, childGrid.view_id],
  ]) {
    const reopened = await resolveWikiPath(owner, address.workspace_slug, address.page_slug);
    assert.equal(reopened.workspace_id, id);
    assert.equal(reopened.page_id, pageId);
  }
  if (process.env.WIKI_BROWSER_SMOKE === '1') {
    const sidebar = {
      version: 1,
      sections: [{
        id: 'records', label: 'Source records', items: [index.view_id, {
          id: 'review-databases', label: 'Review databases', initial_expanded: false, items: [view.view_id],
        }],
      }],
      flatten_view_ids: [],
      omitted_view_ids: [],
      view_icons: { [view.view_id]: { type: 'emoji', value: '📚' } },
    };
    const extra = { ...importedSpace.extra, wiki_sidebar: sidebar };
    const updateExtra = `/api/workspace/${id}/page-view/${importedSpace.view_id}/update-extra`;
    await appData(updateExtra, json('POST', { extra: JSON.stringify(extra) }, owner));
    const updatedSpace = (await folder(owner, id)).children.find((space) => space.view_id === importedSpace.view_id);
    assert.deepEqual(updatedSpace?.extra, extra, 'The imported space did not persist the sidebar and its original extra fields');
    assert.deepEqual(updatedSpace.children.map((child) => child.view_id),
      importedSpace.children.map((child) => child.view_id), 'Saving sidebar metadata changed the stored folder order');
    await expectDenied(wikiPathEndpoint, json('POST', {
      workspace: reviewsAddress.workspace_slug, page: reviewsAddress.page_slug,
    }), 'A signed-out user could resolve the projected sidebar’s Reviews address');

    await recordBrowserCheck(verifyImportedRowInBrowser({
      origin, credentials, workspaceId: id, viewId: index.view_id, databaseViewId: view.view_id,
      canonicalPath, canonicalDatabasePath,
      first: {
        rowId: first.id, documentId: rowDocumentId(first.id),
        body: 'Body of the first record.', otherBody: 'Body of the second record.', filename: 'First file.pdf',
        bytes: Buffer.from('%PDF-1.4\nFirst private attachment\n%%EOF\n'),
      },
      second: {
        rowId: second.id, documentId: rowDocumentId(second.id),
        body: 'Body of the second record.', otherBody: 'Body of the first record.', filename: 'Second file.pdf',
        bytes: Buffer.from('%PDF-1.4\nSecond private attachment\n%%EOF\n'),
      },
      nestedDatabase: { path: canonicalChildPath, linkTitle: 'Open follow-up table', rowTitle: 'Checklist' },
    }), 'The imported sidebar opened the readable Reviews page, and the Index link still opened the Second record, PDF, and Follow-ups Grid');
  }
}

async function folder(token, workspaceId) {
  return appData(`/api/workspace/${workspaceId}/folder?depth=4`, json('GET', undefined, token));
}

async function createPrivateSpace(owner, workspaceId, name) {
  return appData(`/api/workspace/${workspaceId}/space`, json('POST', {
    name, space_permission: 1, space_icon: 'space_icon_1', space_icon_color: '0xFFA34AFD',
  }, owner));
}

async function verifyRestrictedProjectAlias(owner, member, workspaceId, projects, projectView, tasks, taskView) {
  const workspace = `/api/workspace/${workspaceId}`;
  const directory = `${workspace}/database`;
  const get = (path, token) => appData(path, json('GET', undefined, token));
  const aliasName = 'Projects permission fixture';
  await appData(`${workspace}/page-view/${projectView.view_id}/database-view`,
    json('POST', { name: aliasName, layout: 1 }, owner));
  const catalog = await get(directory, owner);
  const alias = catalog.find((db) => db.id === projects.id)?.views.find((view) => view.name === aliasName);
  assert.ok(alias, 'The disposable linked Grid was not registered on Projects');
  assert.notEqual(alias.view_id, projectView.view_id);
  const gridPath = databaseByView(directory, projectView.view_id);
  const aliasPath = databaseByView(directory, alias.view_id);
  const pagePath = `${workspace}/page-view/${alias.view_id}`;
  const access = (view) => [{ id: projects.id, views: [view] }];
  assert.deepEqual(await get(aliasPath, member), access(alias));

  const privateSpace = await createPrivateSpace(owner, workspaceId, 'Private Projects fixture');
  const moveAlias = (parent) => appData(`${pagePath}/move`, json('POST', { new_parent_view_id: parent }, owner));
  await moveAlias(privateSpace.view_id);
  assert.deepEqual(await get(aliasPath, owner), access(alias));
  assert.deepEqual(await get(gridPath, member), [], 'The public alias revealed a database with a private linked view');
  assert.deepEqual(await get(aliasPath, member), [], 'The private alias revealed its database to another member');
  const memberCatalog = await get(directory, member);
  assert.ok(!memberCatalog.some((db) => db.id === projects.id), 'The full directory exposed a mixed-visibility database');
  assert.deepEqual(await get(databaseByView(directory, taskView.view_id), member), [{ id: tasks.id, views: [taskView] }],
    'Hiding Projects also hid the unrelated shared Tasks database');

  await appData(`${pagePath}/move-to-trash`, json('POST', undefined, owner));
  assert.deepEqual(await get(aliasPath, owner), [], 'The directory returned a trashed alias');
  assert.deepEqual(await get(gridPath, owner), [], 'A visible alias exposed a database with a trashed linked view');
  await appData(`${pagePath}/restore-from-trash`, json('POST', undefined, owner));
  await moveAlias(projectView.view_id);
  assert.deepEqual(await get(gridPath, member), access(projectView), 'Restoring both shared aliases did not restore member access');
}

async function inviteMember(owner, member, email, workspaceId) {
  await appData(`/api/workspace/${workspaceId}/invite`, json('POST', [
    { email, role: 'Member', skip_email_send: true },
  ], owner));
  const invitations = await appData('/api/workspace/invite', json('GET', undefined, member));
  const invitation = invitations.find((entry) => entry.workspace_id === workspaceId);
  assert.ok(invitation, 'The named test invitation was not issued');
  await appData(`/api/workspace/accept-invite/${invitation.invite_id}`, json('POST', undefined, member));
  const members = await appData(`/api/workspace/${workspaceId}/member`, json('GET', undefined, owner));
  assert.equal(members.find((entry) => entry.email === email)?.role, 'Member');
}

async function verifyOwnerDirectory({ owner, other, browser, otherWorkspace }) {
  const { rename, writeFile } = await import('node:fs/promises');
  const { verifyDirectoryInBrowser } = await import('./smoke-browser.mjs');
  const { workspaceId } = browser;
  const path = `/api/workspace/${workspaceId}/directory`;
  const ownerGet = json('GET', undefined, owner);
  const otherGet = json('GET', undefined, other);
  const profile = await appData('/api/user/profile', ownerGet);
  const member = await appData('/api/user/profile', otherGet);
  const members = async () => (await appData(`/api/workspace/${workspaceId}/member`, ownerGet))
    .map(({ email, role }) => [email, role]).sort();
  const before = await members();
  await expectDenied(path, ownerGet, 'Directory must be disabled before configuration');
  const dir = await mkdtemp(join(tmpdir(), 'wiki-directory-'));
  const snapshot = {
    synced_at: Math.floor(Date.now() / 1000),
    entries: [
      { id: '10001', name: 'Casey Example', email: 'casey@walkup.studio', suspended: false, archived: false },
      { id: '10002', name: 'Jordan Example', email: 'jordan@walkup.studio', suspended: true, archived: false },
    ],
  };
  async function publish() {
    await writeFile(join(dir, 'next.json'), JSON.stringify(snapshot), { mode: 0o600 });
    await rename(join(dir, 'next.json'), join(dir, 'directory.json'));
  }
  async function configureDirectory(allowedUserId) {
    // Only the disposable loopback stack can reach this fixture. Reload nginx
    // after replacing the API container so its upstream address is current.
    const compose = ['compose', '--project-name', 'wiki-pilot', '--env-file', 'deploy/wiki/.env.example',
      '-f', 'deploy/wiki/compose.yml', '-f', 'deploy/wiki/compose.directory.yml'];
    for (const service of ['appflowy_cloud', 'gateway']) {
      execFileSync('docker', [...compose, 'up', '--detach', '--no-build', '--wait', '--wait-timeout', '180',
        '--no-deps', '--force-recreate', service], {
        env: { ...process.env, WIKI_DIRECTORY_HOST_DIR: dir, WIKI_DIRECTORY_OWNER_ID: allowedUserId,
          WIKI_DIRECTORY_WORKSPACE_ID: workspaceId },
        stdio: 'inherit',
      });
    }
    for (let attempt = 0; attempt < 30; attempt += 1) {
      if (await request('/health').then((response) => response.ok, () => false)) return;
      await wait(500);
    }
    assert.fail('Directory fixture gateway did not become ready');
  }
  try {
    await publish();
    // Prove that a matching UUID cannot substitute for current ownership.
    await configureDirectory(member.uuid);
    await expectDenied(path, otherGet, 'The configured user was not a current workspace owner');
    await configureDirectory(profile.uuid);
    const response = await ok(path, ownerGet);
    assert.match(response.headers.get('cache-control') ?? '', /no-store/);
    assert.deepEqual((await response.json()).data, snapshot);
    await expectDenied(path, {}, 'Signed-out readers could access the roster');
    await expectDenied(path, otherGet, 'A workspace member could read the roster');
    await expectDenied(`/api/workspace/${otherWorkspace}/directory`, ownerGet,
      'The owner could read the roster in another workspace');
    await verifyDirectoryInBrowser(browser, async () => {
      snapshot.entries[0].name = 'Casey Renamed';
      await publish();
    });
    assert.deepEqual(await members(), before, 'Directory reads changed membership or roles');
    console.log('Owner-only Wiki Admin directory, snapshot replacement and access isolation verified');
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

function workspaceConnectionStatus(workspaceId, token) {
  const endpoint = new URL(`/ws/v2/${workspaceId}`, origin);
  endpoint.search = new URLSearchParams({
    token, deviceId: randomUUID(), clientId: String(randomInt(1, 2 ** 31)),
  });
  return new Promise((resolve, reject) => {
    // Use the standard WebSocket upgrade on the same path as the browser.
    const connection = httpRequest(endpoint, {
      headers: {
        Connection: 'Upgrade',
        Upgrade: 'websocket',
        'Sec-WebSocket-Key': randomBytes(16).toString('base64'),
        'Sec-WebSocket-Version': '13',
      },
      signal: AbortSignal.timeout(10_000),
    });
    connection.once('upgrade', (response, socket) => {
      socket.destroy();
      resolve(response.statusCode);
    });
    connection.once('response', (response) => {
      response.resume();
      resolve(response.statusCode);
    });
    connection.once('error', () => reject(new Error('The pilot WebSocket request failed')));
    connection.end();
  });
}

function appendParagraph(text, token) {
  return json('POST', {
    blocks: [{ type: 'paragraph', data: { delta: [{ insert: text }] } }],
  }, token);
}

function createDocument(token, workspaceId, parentId, name) {
  return appData(`/api/workspace/${workspaceId}/page-view`, json('POST', {
    parent_view_id: parentId, layout: 0, name,
  }, token));
}

function hasView(view, viewId) {
  return view.view_id === viewId || view.children.some((child) => hasView(child, viewId));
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

const ownerCredentials = userCredentials();
const owner = await newUser(ownerCredentials);
const ownerToDos = await verifyStarterToDos(owner);
if (process.env.WIKI_BROWSER_SMOKE === '1') {
  const starterWorkspace = ownerToDos.workspace_id;
  const resolveViewPath = async (id) => readablePagePath(await resolveWikiPath(owner, starterWorkspace, id));
  const space = await appData(`/api/workspace/${starterWorkspace}/space`, json('POST', {
    name: 'Template workshop', space_permission: 0, space_icon: 'space_icon_1', space_icon_color: '0xFFA34AFD',
  }, owner));
  const anchor = await createDocument(owner, starterWorkspace, space.view_id, 'Template workshop notes');
  await recordBrowserCheck(verifyStudioTemplatesInBrowser({
    origin, credentials: ownerCredentials, workspaceId: starterWorkspace, viewId: anchor.view_id,
    parentId: space.view_id, canonicalPath: await resolveViewPath(anchor.view_id), resolveViewPath,
    read: (path) => appData(path, json('GET', undefined, owner)),
  }), 'Chrome created all 30 studio templates and reopened saved edits in a document and database');
}
const otherCredentials = userCredentials();
const { email: otherEmail } = otherCredentials;
const other = await newUser(otherCredentials);
const [otherStarter] = await appData('/api/workspace', json('GET', undefined, other));
assert.equal(otherStarter.workspace_name, 'My Workspace');
const otherStarterAddress = await resolveWikiPath(other, otherStarter.workspace_id);
assert.notEqual(otherStarterAddress.workspace_slug, ownerToDos.workspace_slug);
const otherReopened = await resolveWikiPath(other, otherStarterAddress.workspace_slug);
assert.equal(otherReopened.workspace_id, otherStarter.workspace_id);
await expectDenied(wikiPathEndpoint, json('POST', {
  workspace: ownerToDos.workspace_slug, page: ownerToDos.page_slug,
}), 'A signed-out user could resolve the starter Wiki address');
await expectDenied(wikiPathEndpoint, json('POST', {
  workspace: ownerToDos.workspace_slug, page: ownerToDos.page_slug,
}, other), 'The same workspace title allowed access to a different member’s Wiki address', { concealed: true });
await verifyRestoredNotionProperties(owner, other, ownerCredentials);
await verifyModernNotionImport(owner, other, ownerCredentials);
await verifyRowImageImport(owner, other, false);
await verifyRowImageImport(owner, other, true);
const projectId = await importWorkspace(owner, 'project&task.zip', 'Wiki project fixture');
const projectFolder = await folder(owner, projectId);
const projectPage = projectFolder.children.find((space) => space.name === 'Imported Space')
  ?.children.find((page) => page.name === 'Projects & Tasks');
assert.ok(projectPage, 'Notion page hierarchy was not preserved');
assert.deepEqual(projectPage.children.map((page) => page.name).sort(), ['Projects', 'Tasks']);

const otherWorkspaces = await appData('/api/workspace', json('GET', undefined, other));
assert.ok(!otherWorkspaces.some((entry) => entry.workspace_id === projectId));
await expectDenied(
  `/api/workspace/${projectId}/folder?depth=4`, json('GET', undefined, other),
  'An uninvited account could read the imported workspace',
);

const databasePath = `/api/workspace/${projectId}/database`;
const projectDatabases = await appData(databasePath, json('GET', undefined, owner));
const projects = projectDatabases.find((database) => database.views.some((view) => view.name === 'Projects'));
assert.ok(projects, 'The imported projects database was not found');
const projectView = projects.views.find((view) => view.name === 'Projects');
const tasks = projectDatabases.find((database) => database.views.some((view) => view.name === 'Tasks'));
assert.ok(tasks && tasks.id !== projects.id, 'The fixture requires two distinct physical databases');
const taskView = tasks.views.find((view) => view.name === 'Tasks');
const scopedProjects = databaseByView(databasePath, projectView.view_id);
assert.deepEqual(await appData(scopedProjects, json('GET', undefined, owner)), [{ id: projects.id, views: [projectView] }],
  'Looking up Projects also returned an unrelated database or alias');
assert.deepEqual(await appData(databaseByView(databasePath, randomUUID()), json('GET', undefined, owner)), [],
  'An unregistered view returned a database');
await expectDenied(scopedProjects, json('GET'), 'A signed-out request could look up a database by view');
await expectDenied(scopedProjects, json('GET', undefined, other), 'An uninvited account could look up a database by view');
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
assert.equal(await workspaceConnectionStatus(projectId, other), 101,
  'The named member could not join the workspace realtime session');
for (const path of [cellAsset, rowAsset]) {
  assert.ok((await (await ok(path, json('GET', undefined, other))).arrayBuffer()).byteLength > 0);
}

if (process.env.WIKI_BROWSER_SMOKE === '1') {
  const projectAddress = await resolveWikiPath(other, projectId, projectView.view_id);
  const fields = await appData(`${databasePath}/${projects.id}/fields`, json('GET', undefined, owner));
  const primary = fields.find((field) => field.is_primary);
  assert.ok(primary, 'The Projects fixture has no primary field');
  let priorRows = projectRows.map((row) => row.id);
  await recordBrowserCheck(verifyDatabaseRowsInBrowser({
    origin,
    workspaceId: projectId,
    viewId: projectView.view_id,
    canonicalPath: readablePagePath(projectAddress),
    credentials: otherCredentials,
    documentIdForRow: rowDocumentId,
    waitForNewRow: async (afterId) => {
      for (let attempt = 0; attempt < 30; attempt += 1) {
        const rows = (await appData(rowPath, json('GET', undefined, owner))).map((row) => row.id);
        if (rows.length === priorRows.length + 1) {
          const added = rows.find((id) => !priorRows.includes(id));
          assert.ok(added, 'The database has no unique new row');
          const expected = [...priorRows];
          expected.splice(afterId ? expected.indexOf(afterId) + 1 : expected.length, 0, added);
          assert.deepEqual(rows, expected, 'The new row changed the expected database order');
          priorRows = rows;
          return added;
        }
        await wait(500);
      }
      assert.fail('The browser-created row did not appear in the database');
    },
    verifyRow: async (rowId, title, documentText) => {
      const query = new URLSearchParams({ ids: rowId });
      const docPath = `/api/workspace/v1/${projectId}/collab/${rowDocumentId(rowId)}/json?collab_type=0`;
      let titleSaved = false;
      let documentSaved = !documentText;
      let documentStatus;
      for (let attempt = 0; attempt < 30; attempt += 1) {
        const [row] = await appData(`${rowPath}/detail?${query}`, json('GET', undefined, owner));
        // The row-details API exposes cells by field name.
        titleSaved = row?.cells?.[primary.name] === title;
        if (documentText) {
          const response = await request(docPath, json('GET', undefined, owner));
          documentStatus = response.status;
          const document = response.ok ? await response.json() : undefined;
          documentSaved = document?.code === 0 && JSON.stringify(document.data.collab).includes(documentText);
        }
        if (titleSaved && documentSaved) return;
        await wait(500);
      }
      assert.ok(titleSaved, 'The owner did not read back the browser row title from the row-details API');
      assert.ok(documentSaved, `The owner did not read back the browser row body (document API HTTP ${documentStatus})`);
    },
  }), 'Named member created, opened, edited, and duplicated a database row in Chrome');
}

await verifyRestrictedProjectAlias(owner, other, projectId, projects, projectView, tasks, taskView);
console.log('Single-view lookup verified for matching, missing, public, private, and trashed database aliases');
await appData(`/api/workspace/${projectId}/leave`, json('POST', undefined, other));
assert.equal((await request(rowAsset, json('GET', undefined, other))).status, 403);
assert.ok([401, 403].includes(await workspaceConnectionStatus(projectId, other)),
  'The workspace realtime session accepted a departed member');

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

const originalEditorName = 'Editor fixture';
const editorPage = await createDocument(other, blogId, blogPage.view_id, originalEditorName);
const editorPath = `/api/workspace/${blogId}/page-view/${editorPage.view_id}`;
const editorName = 'Edited by an invited member';
const editorText = 'The invited editor can save a paragraph.';
const editorAddress = await resolveWikiPath(other, blogId, editorPage.view_id);
const canonicalEditorPath = readablePagePath(editorAddress);
assert.match(canonicalEditorPath, /^\/app\/wiki-attachment-fixture(?:-[0-9]+)?\/editor-fixture$/);
await appData('/api/workspace', json('PATCH', {
  workspace_id: blogId, workspace_name: 'Renamed attachment fixture',
}, owner));
await appData(`${editorPath}/update-name`, json('POST', { name: editorName }, other));
const renamedEditor = await resolveWikiPath(other, editorAddress.workspace_slug, editorAddress.page_slug);
assert.equal(renamedEditor.workspace_id, blogId);
assert.equal(renamedEditor.page_id, editorPage.view_id);
assert.equal(readablePagePath(renamedEditor), canonicalEditorPath,
  'Renaming a workspace or page changed its previously assigned address');
assert.equal(readablePagePath(await resolveWikiPath(other, blogId, editorPage.view_id)), canonicalEditorPath,
  'The UUID deep link lost its original readable address after a rename');

const collision = await createDocument(owner, blogId, blogPage.view_id, originalEditorName);
const duplicate = await createDocument(owner, blogId, blogPage.view_id, originalEditorName);
const [collisionAddress, duplicateAddress, retryAddress] = await Promise.all([
  resolveWikiPath(owner, blogId, collision.view_id),
  resolveWikiPath(owner, blogId, duplicate.view_id),
  resolveWikiPath(other, blogId, collision.view_id),
]);
assert.equal(readablePagePath(retryAddress), readablePagePath(collisionAddress),
  'Concurrent requests assigned different addresses to the same page');
const assignedPaths = [canonicalEditorPath, readablePagePath(collisionAddress), readablePagePath(duplicateAddress)];
assert.equal(new Set(assignedPaths).size, 3, 'Pages with the same original title were assigned the same address');
for (const [page, address] of [[collision, collisionAddress], [duplicate, duplicateAddress]]) {
  const reopened = await resolveWikiPath(other, address.workspace_slug, address.page_slug);
  assert.equal(reopened.page_id, page.view_id);
}
assert.equal((await resolveWikiPath(other, editorAddress.workspace_slug, editorAddress.page_slug)).page_id,
  editorPage.view_id, 'Reusing the original page title repointed an existing bookmark');
await appData(`/api/workspace/${blogId}/page-view/${duplicate.view_id}/move-to-trash`, json('POST', undefined, owner));
const replacement = await createDocument(owner, blogId, blogPage.view_id, originalEditorName);
const replacementPath = readablePagePath(await resolveWikiPath(owner, blogId, replacement.view_id));
assert.ok(!assignedPaths.includes(replacementPath), 'A new page reused a previously assigned address');
await expectDenied(wikiPathEndpoint, json('POST', {
  workspace: duplicateAddress.workspace_slug, page: duplicateAddress.page_slug,
}, owner), 'A trashed page address remained open or was assigned to its replacement', { concealed: true });

await appData(`${editorPath}/append-block`, appendParagraph(editorText, other));
const saved = await appData(editorPath, json('GET', undefined, owner));
assert.equal(saved.view.name, editorName);
assert.ok(saved.data.encoded_collab.length > 0, 'The saved page collab is empty');
const editorContentPath = `/api/workspace/v1/${blogId}/collab/${editorPage.view_id}/json?collab_type=0`;
const savedContent = await appData(editorContentPath, json('GET', undefined, owner));
assert.ok(JSON.stringify(savedContent.collab).includes(editorText), 'The saved paragraph did not read back');
if (process.env.WIKI_BROWSER_SMOKE === '1') {
  const parentAddress = await resolveWikiPath(owner, blogId, blogPage.view_id);
  await recordBrowserCheck(verifyWikiInBrowser({
    origin,
    workspaceId: blogId,
    viewId: editorPage.view_id,
    canonicalPath: canonicalEditorPath,
    documentName: editorName,
    parent: { name: blogPage.name, viewId: blogPage.view_id, path: readablePagePath(parentAddress) },
    credentials: ownerCredentials,
  }), 'Walkup Wiki branding, readable direct links, history, and legacy plan links verified in Chrome');
  await recordBrowserCheck(verifyEditorInBrowser({
    origin,
    asset,
    workspaceId: blogId,
    viewId: editorPage.view_id,
    canonicalPath: canonicalEditorPath,
    credentials: otherCredentials,
    savedText: editorText,
    verifySaved: async (browserText) => {
      for (let attempt = 0; attempt < 30; attempt += 1) {
        const { collab } = await appData(editorContentPath, json('GET', undefined, owner));
        if (JSON.stringify(collab).includes(browserText)) return true;
        await wait(500);
      }
      return false;
    },
  }), 'Browser password sign-in, saved editing, logout, and OAuth callback return verified');
}

if (process.env.WIKI_DIRECTORY_SMOKE === '1') {
  await verifyOwnerDirectory({
    owner, other, otherWorkspace: projectId,
    browser: { origin, workspaceId: blogId, viewId: editorPage.view_id,
      canonicalPath: canonicalEditorPath, credentials: ownerCredentials },
  });
}

const privateSpace = await createPrivateSpace(owner, blogId, 'Private attachment fixture');
const privatePage = await createDocument(owner, blogId, privateSpace.view_id, 'Private page fixture');
const privatePagePath = `/api/workspace/${blogId}/page-view/${privatePage.view_id}`;
assert.equal((await appData(privatePagePath, json('GET', undefined, owner))).view.view_id,
  privatePage.view_id);
assert.ok(!hasView(await folder(other, blogId), privatePage.view_id),
  'The private page appeared in another member’s folder');
await expectDenied(privatePagePath, json('GET', undefined, other),
  'Another member could open a private page', { concealed: true });
const privateAddress = await resolveWikiPath(owner, blogId, privatePage.view_id);
assert.equal(privateAddress.page_id, privatePage.view_id);
await expectDenied(wikiPathEndpoint, json('POST', {
  workspace: privateAddress.workspace_slug, page: privateAddress.page_slug,
}, other), 'The readable URL resolver revealed a private page to another member', { concealed: true });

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

const membershipPath = `/api/workspace/${blogId}/member`;
await appData(membershipPath, json('PUT', { email: otherEmail, role: 'Guest' }, owner));
const guestMembers = await appData(membershipPath, json('GET', undefined, other));
assert.equal(guestMembers.find((entry) => entry.email === otherEmail)?.role, 'Guest');
await expectDenied(`${editorPath}/append-block`, appendParagraph('Guest edit fixture', other),
  'An editor could still write after losing the member role');
assert.equal((await request(asset, json('GET', undefined, other))).status, 403,
  'A downgraded member could still read attachments');
await appData(`/api/workspace/${blogId}/leave`, json('POST', undefined, other));
assert.equal((await request(asset, json('GET', undefined, other))).status, 403);

for (const [path, options, statuses = [404]] of [
  [`${editorPath}/publish`, json('POST', { publish_name: 'wiki-smoke' }, owner)],
  [`/api/workspace/${blogId}/publish`, json('POST', {}, owner)],
  [`/api/workspace/v1/published-info/${editorPage.view_id}`],
  [`/api/workspace/${blogId}/invite-code`, json('GET', undefined, owner)],
  // The generic single-segment workspace resource can still return method-not-allowed.
  ['/api/workspace/join-by-invite-code', json('POST', {}), [404, 405]],
]) {
  assert.ok(statuses.includes((await request(path, options)).status),
    'A sharing route was available in private mode');
}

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
if (browserFailures.length) {
  throw new AggregateError(browserFailures, 'Wiki browser verification failed');
}
console.log('Wiki sign-in, named access, editing, private pages, Notion import, and attachment permissions verified');
